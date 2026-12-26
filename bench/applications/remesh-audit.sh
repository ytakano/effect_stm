#!/bin/bash
# Run after honeycomb/integration/build.sh, from the repository root.
set -euo pipefail
export LC_ALL=C
base=bench/applications/honeycomb
dir=${1:?new evidence directory}
mkdir "$dir"
map=$(realpath "$dir")/link.map
args=(--locked --manifest-path "$base/target/remesh/Cargo.toml")
cargo +stable tree "${args[@]}" --edges normal,no-proc-macro > "$dir/tree.txt"
cargo +stable rustc "${args[@]}" --target-dir "$base/target" --release --bin remesh -- -C "link-arg=-Wl,-Map=$map"
exe="$base/target/release/remesh"
nm -C "$exe" > "$dir/symbols.txt"
objdump -Cd "$exe" > "$dir/disassembly.txt"
if grep -E 'stm[-_](reference|ir|macros|compiler|conformance|fixtures)\b' \
   "$dir"/{tree.txt,link.map,symbols.txt,disassembly.txt} > "$dir/forbidden.txt"
then exit 1
fi
sha256sum "$exe" "$dir/"{link.map,tree.txt,symbols.txt,disassembly.txt} > "$dir/evidence.sha256"
"$base/integration/check.sh" 2 > "$dir/anchors.log"
cat "$dir/anchors.log"
