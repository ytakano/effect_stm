#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 ]]; then
    echo "Usage: GENMC=/path/to/genmc bash $0 NEW_DIRECTORY" >&2
    exit 2
fi

: "${GENMC:=genmc}"
out=$(realpath -m -- "$1")
mkdir -- "$out"
cd "$(dirname "$0")"
"$GENMC" --version | tee "$out/version.txt"
grep -Fq 'GenMC v0.20.0 ' "$out/version.txt"

# Normal runs must finish. Probes and injected faults must stop at the exact assertion.
check() {
    local id=$bits-$order-$1 expected=$2 rc=0
    shift 2
    local log=$out/$id.log
    local command=("$GENMC" --rc11 --disable-mm-detector --disable-estimation
        --disable-spin-assume --dump-error-graph="$out/$id.dot"
        --output-llvm-after="$out/$id.ll" -- -std=c11 -DBITS="$bits"
        -DPUBLISH="memory_order_$order" "$@")
    printf '%q ' "${command[@]}" > "$log"
    printf '\n' >> "$log"
    /usr/bin/time -q -a -o "$out/cost.tsv" -f "$id\t%e\t%M\t%x" \
        "${command[@]}" >> "$log" 2>&1 || rc=$?
    echo "exit_code=$rc" >> "$log"
    if [[ -n $expected && $rc == 42 && -s $out/$id.dot && -s $out/$id.ll ]] &&
        grep -Fxq "Assertion violation: $expected" "$log"; then
        printf '%s\treached\t%s\n' "$id" "$expected"
    elif [[ -z $expected && $rc == 0 && -s $out/$id.ll ]] &&
        grep -Fxq '*** Verification complete.' "$log" &&
        grep -Fxq 'No errors were detected.' "$log" &&
        grep -Exq 'Number of complete executions explored: [1-9][0-9]*' "$log" &&
        ! grep -Eq 'blocked executions|exceeded bound' "$log"; then
        printf '%s\tcomplete\t%s\n' "$id" "$(awk '/^Number of complete executions explored:/ {print $NF}' "$log")"
    else
        cat "$log" >&2
        exit 1
    fi
}

probe() {
    local branch=$1
    shift
    check "$branch" "PROBE != $branch" -DPROBE="$branch" "$@"
}

for bits in 32 64; do
    for order in seq_cst release; do
        check norec '' norec.c
        check norec-same '' -DSAME_FIRST norec.c
        check norec-limit '' -DLIMITED norec.c
        probe REFRESH norec.c
        probe DIFFERENT norec.c
        probe ROUND_TRIP norec.c
        probe SECOND_LOSS -DSAME_FIRST norec.c
        probe SECOND_LIMIT -DLIMITED norec.c
        check norec-fault 'candidate == expected' -DKEEP_STALE norec.c

        check multiverse '' multiverse.c
        check multiverse-promote '' -DPROMOTE multiverse.c
        check multiverse-warm '' -DWARM multiverse.c
        probe UNCONFIRMED multiverse.c
        probe HISTORICAL multiverse.c
        probe PROMOTION_LOST -DPROMOTE multiverse.c
        probe PROMOTED -DPROMOTE multiverse.c
        probe FULL -DWARM multiverse.c
        probe REUSED -DWARM multiverse.c
        probe RECOVERED -DWARM multiverse.c
        check multiverse-fault 'candidate == expected' -DIGNORE_HISTORY multiverse.c
    done
    order=relaxed
    check norec 't.seen[0] + t.seen[1] == 100' -DPAIR_ONLY norec.c
    check multiverse 'candidate == expected' multiverse.c
done | tee "$out/summary.tsv"
