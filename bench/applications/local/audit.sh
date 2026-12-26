#!/bin/bash
# Build the two isolated host binaries and keep evidence for each executable.
set -euo pipefail
export LC_ALL=C
root=bench/applications/local
target=target/application-local
output=${1:-results/applications/audit-local}
mkdir -p "$(dirname "$output")"
mkdir "$output"
python3 -B -m bench.applications.local.audit start "$output"
cargo +stable fmt --manifest-path "$root/Cargo.toml" -- --check
cargo +stable build --locked --release --bin app-measure --features nix \
    --manifest-path bench/applications/instruments/Cargo.toml --target-dir "$target"
for mode in normal counts; do
    out="$output/$mode"
    mkdir "$out"
    opts=(--locked --manifest-path "$root/Cargo.toml")
    dest="$target"
    if [[ $mode == counts ]]; then
        dest="$target-counts"
        opts+=(--features counts)
    fi
    cargo +stable clippy "${opts[@]}" --target-dir "$dest" --all-targets -- -D warnings
    cargo +stable test "${opts[@]}" --target-dir "$dest" > "$out/tests-dev.log"
    cargo +stable test "${opts[@]}" --target-dir "$dest" --release > "$out/tests.log"
    cargo +stable tree "${opts[@]}" --edges normal,no-proc-macro > "$out/tree.txt"
    cargo +stable tree "${opts[@]}" --edges features > "$out/features.txt"
    grep -q 'stm-backends feature "version64"' "$out/features.txt"
    if grep -E 'stm-backends feature "(version32|test-hooks)"' "$out/features.txt"; then exit 1; fi
    map=$(realpath "$out")/link.map
    cargo +stable rustc "${opts[@]}" --release --target-dir "$dest" --bin local-search -- -C "link-arg=-Wl,-Map=$map"
    exe="$dest/release/local-search"
    nm -C "$exe" > "$out/symbols.txt"
    objdump -Cd "$exe" > "$out/disassembly.txt"
    if grep -E 'stm[-_](reference|ir|macros|compiler|conformance|fixtures)\b' \
        "$out"/{tree.txt,link.map,symbols.txt,disassembly.txt} > "$out/forbidden.txt"; then exit 1; fi
    sha256sum "$exe" "$target/release/app-measure" "$root/"{Cargo.toml,Cargo.lock,src/*.rs,src/*/*.rs} \
        "$out/"{link.map,tree.txt,features.txt,symbols.txt,disassembly.txt} > "$out/evidence.sha256"
    sha256sum --check "$out/evidence.sha256"
done
python3 -B -m bench.applications.local.audit finish "$output"
