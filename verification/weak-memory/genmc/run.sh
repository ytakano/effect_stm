#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 2 || ( $1 != smoke && $1 != tl2 && $1 != next && $1 != rights && $1 != recovery && $1 != controls && $1 != table ) ]]; then
    echo "Usage: GENMC=/path/to/genmc bash $0 {smoke|tl2|next|rights|recovery|controls|table} NEW_DIRECTORY" >&2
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
    /usr/bin/time -q -a -o "$out/cost.tsv" -f "$id\t%e\t%M\t%x" \
        "${command[@]}" >> "$log" 2>&1 || rc=$?
    echo "exit_code=$rc" >> "$log"
    if [[ -z $expected ]]; then
        if [[ $rc != 0 || ! -s $out/$id.ll ]] || ! grep -Fxq '*** Verification complete.' "$log" ||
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

smoke() {
    check relaxed 'data != 0' -DPUBLISH=memory_order_relaxed publication.c
    check release '' -DPUBLISH=memory_order_release publication.c
    check release-new 'data != 1' -DPUBLISH=memory_order_release -DPROBE_NEW publication.c
}

tl2() {
    local bits order id
    local status='history[0].result != PROBE_STATUS && history[1].result != PROBE_STATUS'
    local new='!history[1].returned[1] || history[1].observed[0] != NEXT_X'
    for bits in 32 64; do
        for order in seq_cst release; do
            id=$bits-$order
            local flags=(-DBITS="$bits" -DPUBLISH="memory_order_$order")
            check "$id-c05" '' "${flags[@]}" -DCASE=5 tl2.c
            check "$id-c06" '' "${flags[@]}" -DCASE=6 tl2.c
            check "$id-c07" '' "${flags[@]}" -DCASE=7 tl2.c
            check "$id-c07-reverse" '' "${flags[@]}" -DCASE=7 -DREVERSE tl2.c
            check "$id-c07-abort" '' "${flags[@]}" -DCASE=7 -DCANCEL tl2.c

            check "$id-c05-lock-cas" "$status" "${flags[@]}" -DCASE=5 -DPROBE_STATUS=LOCK_CAS tl2.c
            check "$id-c05-validate" "$status" "${flags[@]}" -DCASE=5 -DPROBE_STATUS=VALIDATION tl2.c
            check "$id-c06-clock-cas" "$status" "${flags[@]}" -DCASE=6 -DPROBE_STATUS=CLOCK_CAS tl2.c
            check "$id-c06-validate" "$status" "${flags[@]}" -DCASE=6 -DPROBE_STATUS=VALIDATION tl2.c
            check "$id-c07-new" "$new" "${flags[@]}" -DCASE=7 -DPROBE_NEW tl2.c
            check "$id-c07-reverse-new" "$new" "${flags[@]}" -DCASE=7 -DREVERSE -DPROBE_NEW tl2.c
            check "$id-c07-abort-new" "$new" "${flags[@]}" -DCASE=7 -DCANCEL -DPROBE_NEW tl2.c
            check "$id-c07-aborted" "$status" "${flags[@]}" -DCASE=7 -DCANCEL -DPROBE_STATUS=ABORTED tl2.c
        done
    done
}

next() {
    local bits
    for bits in 32 64; do
        check "$bits-sc" '' -DBITS="$bits" -DPUBLISH=memory_order_seq_cst -DPROBE_BUSY next.c
        check "$bits-release" '' -DBITS="$bits" -DPUBLISH=memory_order_release next.c
        check "$bits-both-busy" '!saw_busy[0] || !saw_busy[1]' \
            -DBITS="$bits" -DPUBLISH=memory_order_release -DPROBE_BUSY next.c
    done
}

recovery() {
    local bits order id
    for bits in 32 64; do
        for order in seq_cst release; do
            id=$bits-$order
            local flags=(-DBITS="$bits" -DPUBLISH="memory_order_$order")
            check "$id-retry" '' "${flags[@]}" recovery.c
            check "$id-limit" '' "${flags[@]}" -DNEAR_LIMIT recovery.c
            check "$id-partial" '!reached' "${flags[@]}" '-DPROBE=PARTIAL_RETRY' recovery.c
            check "$id-stale" '!reached' "${flags[@]}" '-DPROBE=STALE_RETRY' recovery.c
            check "$id-exhausted" '!reached' "${flags[@]}" -DNEAR_LIMIT -DPROBE=exhausted recovery.c
        done
    done
}

controls() {
    local order bits
    for order in seq_cst release; do
        check "global-$order" '' -DPUBLISH="memory_order_$order" global.c
        check "global-$order-new" '!read_new' -DPUBLISH="memory_order_$order" -DPROBE_NEW global.c
    done
    local relaxed=-DPUBLISH=memory_order_relaxed
    local mixed='t->observed[0] + t->observed[1] == 100'
    check global-relaxed 'left + right == 100' "$relaxed" global.c
    check rights-relaxed 'x + y == 100' -DSUCCESS=memory_order_relaxed -DCLEANUP=memory_order_seq_cst rights.c
    for bits in 32 64; do
        check "tl2-$bits-relaxed" "$mixed" "$relaxed" -DBITS="$bits" -DCASE=7 -DPAIR_ONLY tl2.c
        check "dctl-$bits-relaxed" "$mixed" "$relaxed" -DBITS="$bits" -DCASE=PAIR -DOVERWRITE=0 ../owner/owner.c
        check "dcotl-$bits-relaxed" "$mixed" "$relaxed" -DBITS="$bits" -DCASE=PAIR -DOVERWRITE=1 ../owner/owner.c
    done
}

rights() {
    local site success cleanup
    for site in baseline fixed-release segmented-release segmented-publish; do
        success=seq_cst
        cleanup=seq_cst
        if [[ $site == *-release ]]; then cleanup=release; fi
        if [[ $site == fixed-release || $site == segmented-publish ]]; then success=release; fi
        local flags=(-DSUCCESS=memory_order_$success -DCLEANUP=memory_order_$cleanup)
        check "$site-read" '' "${flags[@]}" rights.c
        check "$site-upgrade" '' "${flags[@]}" -DUPGRADE rights.c
        check "$site-partial" '!partial' "${flags[@]}" -DPROBE_PARTIAL rights.c
        check "$site-upgraded" '!upgraded' "${flags[@]}" -DUPGRADE -DPROBE_UPGRADE rights.c
    done
}

table() {
    local order
    for order in seq_cst release; do
        local flag=-DPUBLISH=memory_order_$order
        check "$order-reuse" '' "$flag" table.c
        check "$order-cancel" '' "$flag" -DCANCEL table.c
        check "$order-late" '!late' "$flag" -DPROBE_LATE table.c
        check "$order-read-new" '!read_new' "$flag" -DPROBE_REUSE table.c
    done
}

"$1" | tee "$out/summary.tsv"
