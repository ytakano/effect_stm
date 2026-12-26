#!/bin/bash
# All source paths are relative to the repository root.
set -euo pipefail
export LC_ALL=C
base=bench/applications
target=target/application-build
evidence=${1:-results/applications/build}
mkdir -p "$target" "$evidence"
for name in instruments graph honeycomb
do
    manifest="$base/$name/Cargo.toml"
    bin=$name-eval
    features=()
    if [[ $name == instruments ]]
    then
        bin=app-measure
        features=(--features nix)
    fi
    options=(--locked --manifest-path "$manifest" "${features[@]}")
    dir="$evidence/$name"
    mkdir "$dir"
    map=$(realpath "$dir")/link.map
    cargo +stable fmt --manifest-path "$manifest" -- --check
    cargo +stable clippy "${options[@]}" --target-dir "$target" --all-targets -- -D warnings
    cargo +stable test "${options[@]}" --target-dir "$target" --release > "$dir/tests.log"
    cargo +stable tree "${options[@]}" --edges normal,no-proc-macro > "$dir/tree.txt"
    cargo +stable tree "${options[@]}" --edges features > "$dir/features.txt"
    cargo +stable rustc "${options[@]}" --target-dir "$target" --release --bin "$bin" \
        -- -C "link-arg=-Wl,-Map=$map"
    exe="$target/release/$bin"
    nm -C "$exe" > "$dir/symbols.txt"
    objdump -Cd "$exe" > "$dir/disassembly.txt"
    if grep -E 'stm[-_](reference|ir|macros|compiler|conformance|fixtures)\b' \
          "$dir"/{tree.txt,link.map,symbols.txt,disassembly.txt} > "$dir/forbidden.txt"
    then
        echo "unexpected dependency or symbol in $dir" >&2
        exit 1
    fi
    if [[ $name != instruments ]]
    then
        grep -q 'stm-backends feature "version64"' "$dir/features.txt"
        if grep -E 'stm-backends feature "(version32|test-hooks)"' "$dir/features.txt"
        then
            exit 1
        fi
        # Inspect macro expansion separately, never link this inspection build.
        cargo +stable expand "${options[@]}" --release --bin "$bin" --target-dir "$target" > "$dir/expanded.rs"
        test -s "$dir/expanded.rs"
    fi
    sha256sum "$exe" "$dir/"{link.map,tree.txt,features.txt,symbols.txt,disassembly.txt} > "$dir/evidence.sha256"
    size "$exe"
done
