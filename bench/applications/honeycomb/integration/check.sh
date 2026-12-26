#!/usr/bin/env bash
set -euo pipefail
base=$(cd "$(dirname "$0")/.." && pwd)
cd "$base"
cpu=${1:?pass one allowed CPU number}
root=$(mktemp -d "$base/target/remesh-check.XXXXXX")
export RAYON_NUM_THREADS=1 HONEYCOMB_ANCHORS=anchors.txt
input=$base/target/remesh/applications/shape.vtk
echo "71a1cc9b1c50e0bf8bf99fdf3f9b3cd8d71d53b48b13d5171b888a709bee1a46  $input" | sha256sum -c -
for mode in upstream ss-auto ss-cell; do
    unset HONEYCOMB_SWAP
    if [[ $mode != upstream ]]; then export HONEYCOMB_SWAP=$mode; fi
    mkdir "$root/$mode"
    (
        cd "$root/$mode"
        timeout 120 taskset -c "$cpu" "$base/target/release/remesh" "$input" 1 1 \
            --clip right --target-length 1 --n-rounds 2 --n-relax-rounds 1 --save-as cmap \
            > run.log 2> swap.log
        cat run.log swap.log
        sha256sum out.cmap anchors.txt
        for kind in vertex edge face; do grep -c "^$kind " anchors.txt; done
        if [[ $mode != upstream ]]; then
            test "$(grep -c "^swap method=$mode " swap.log)" = 2
            grep -q "flips=114 " swap.log
            grep -q "flips=119 " swap.log
            cmp ../upstream/out.cmap out.cmap
            cmp ../upstream/anchors.txt anchors.txt
        fi
    )
done
printf 'Match in %s\n' "$root"
