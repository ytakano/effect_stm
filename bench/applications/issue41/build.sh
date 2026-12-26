#!/bin/sh
# Run from the repository root. All generated sources and cargo outputs
# stay in the ignored measurement directory.
set -eu
export CARGO_NET_OFFLINE=true
here=bench/applications/issue41
out=target/application-issue41
python3 -B "$here/generate.py"
for name in original32 current32 current64
do
    dir="$out/generated/$name"
    case "$name" in
        original32) lock=original; features=ss-stm ;;
        current32) lock=current; features=ss-stm,version32 ;;
        current64) lock=current; features=ss-stm,version64 ;;
    esac
    cp "$here/$lock.lock" "$dir/Cargo.lock"
    (
        cd "$dir"
        export CARGO_TARGET_DIR="$PWD/target"
        cargo +stable fmt
        cargo +stable fmt -- --check
        cargo +stable tree --frozen --edges normal,no-proc-macro --prefix none > runtime.txt
        test -s runtime.txt
        if grep -E '^stm-(macros|compiler|ir|reference|fixtures) ' runtime.txt; then
            echo "unexpected runtime dependency for $name" >&2
            exit 1
        fi
        cargo +stable tree --frozen --format '{p} [{f}]' --prefix none > features.txt
        for crate in effect-stm stm-backends
        do
            grep -E "^${crate} .*\[$features\]$" features.txt
        done
        cargo +stable clippy --frozen --all-targets -- -D warnings
        cargo +stable test --frozen
        cargo +stable build --frozen --release
    )
    cp "$dir/target/release/polymer_schedule" "$out/$name"
    sha256sum "$dir/src/main.rs" "$out/$name"
done
