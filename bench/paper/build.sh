#!/bin/sh
# Run from the repository root. Do not rebuild while collecting a series.
set -eu
target=x86_64-unknown-linux-gnu
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-Ctarget-cpu=znver3"
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS
rustc +stable -Vv | grep -Fx 'release: 1.99.1'
rustc +stable -Vv | grep -Fx 'LLVM version: 23.1.1'
cargo +stable -V | grep '^cargo 1\.99\.1 '
features=paper
case ${1:-normal} in
    diagnostic) features=paper,diagnostic ;;
    normal) ;;
    *) exit 2 ;;
esac
dest="target/paper/${1:-normal}"
mkdir -p "$dest"
git rev-parse HEAD > "$dest/revision"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}"
cargo +stable build --locked --profile paper --target "$target" -p stm-bench --bin paper \
    --features "$features"
cp "$CARGO_TARGET_DIR/$target/paper/paper" "$CARGO_TARGET_DIR/$target/paper/paper.map" "$dest/"
cargo +stable tree --locked --target "$target" --edges normal,no-proc-macro --prefix none \
    -p stm-bench --features "$features" > "$dest/runtime.txt"
cargo +stable tree --locked --target "$target" -e features -f "{p} {f}" \
    -p stm-bench --features "$features" > "$dest/features.txt"
sha256sum Cargo.lock "$dest/paper" "$dest/paper.map"
