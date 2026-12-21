#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 2 || $1 != smoke ]]; then
    echo "Usage: GENMC=/path/to/genmc bash $0 smoke NEW_DIRECTORY" >&2
    exit 2
fi
out=$(realpath -m -- "$2")
mkdir -- "$out"
cd "$(dirname "$0")"
: "${GENMC:=genmc}"
"$GENMC" --version | tee "$out/version.txt"
grep -Fq 'GenMC v0.20.0 ' "$out/version.txt"

# An empty expectation requires completion. A probe must fail exactly where intended.
check() {
    local id=$1 expected=$2 rc=0
    shift 2
    local log="$out/$id.log"
    local command=("$GENMC" --rc11 --disable-mm-detector --disable-estimation
        --disable-spin-assume --dump-error-graph="$out/$id.dot"
        --output-llvm-after="$out/$id.ll" -- -std=c11 "$@")
    printf '%q ' "${command[@]}" > "$log"
    printf '\n' >> "$log"
    "${command[@]}" >> "$log" 2>&1 || rc=$?
    echo "exit_code=$rc" >> "$log"
    if [[ -z $expected ]]; then
        if [[ $rc != 0 ]] || ! grep -Fxq '*** Verification complete.' "$log" ||
            ! grep -Exq 'Number of complete executions explored: [1-9][0-9]*' "$log" ||
            grep -Eq 'blocked executions|exceeded bound' "$log"; then
            cat "$log" >&2
            exit 1
        fi
        printf '%s\tcomplete\t%s\n' "$id" "$(awk '/^Number of complete executions explored:/ {print $NF}' "$log")"
    else
        if [[ $rc != 42 || ! -s "$out/$id.dot" ]] ||
            ! grep -Fxq "Assertion violation: $expected" "$log"; then
            cat "$log" >&2
            exit 1
        fi
        printf '%s\treached\t%s\n' "$id" "$expected"
    fi
}

{
    check relaxed 'data != 0' -DPUBLISH=memory_order_relaxed publication.c
    check release '' -DPUBLISH=memory_order_release publication.c
    check release-new 'data != 1' -DPUBLISH=memory_order_release -DPROBE_NEW publication.c
} | tee "$out/summary.tsv"
