#!/bin/bash
# Audit a separate executable without rebuilding the original G2 programs.
set -euo pipefail
export LC_ALL=C
root=bench/applications/flow
target=target/application-flow
output=${1:-results/applications/audit-flow}
mkdir "$output"
opts=(--locked --manifest-path "$root/Cargo.toml" --target-dir "$target")
cargo +stable fmt --manifest-path "$root/Cargo.toml" -- --check
cargo +stable clippy "${opts[@]}" --all-targets -- -D warnings
cargo +stable test "${opts[@]}" --release > "$output/tests.log"
cargo +stable tree --locked --manifest-path "$root/Cargo.toml" --edges normal,no-proc-macro > "$output/tree.txt"
cargo +stable tree --locked --manifest-path "$root/Cargo.toml" --edges features > "$output/features.txt"
grep -q 'stm-backends feature "version64"' "$output/features.txt"
if grep -E 'stm-backends feature "(version32|test-hooks)"' "$output/features.txt"
then
    exit 1
fi
map=$(realpath "$output")/link.map
cargo +stable rustc "${opts[@]}" --release --bin polymer-flow -- -C "link-arg=-Wl,-Map=$map"
exe="$target/release/polymer-flow"
nm -C "$exe" > "$output/symbols.txt"
objdump -Cd "$exe" > "$output/disassembly.txt"
if grep -E 'stm[-_](reference|ir|macros|compiler|conformance|fixtures)\b' \
    "$output"/{tree.txt,link.map,symbols.txt,disassembly.txt} > "$output/forbidden.txt"
then
    exit 1
fi
sha256sum "$exe" "$root/"{Cargo.toml,Cargo.lock,build.rs,src/*.rs} \
    bench/applications/graph/src/{engine.rs,model.rs,engine/failures.rs} \
    "$output/"{link.map,tree.txt,features.txt,symbols.txt,disassembly.txt} > "$output/evidence.sha256"
sha256sum --check "$output/evidence.sha256"
