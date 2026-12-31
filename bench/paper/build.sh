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
    vg-normal) features=vg-comparison ;;
    vg-diagnostic) features=vg-comparison,diagnostic ;;
    normal) ;;
    *) exit 2 ;;
esac
mkdir -p target/paper
dest=$(mktemp -d "target/paper/${1:-normal}.XXXXXXXX")
revision=$(git rev-parse HEAD)
git diff --exit-code --quiet "$revision" -- crates Cargo.toml Cargo.lock bench/paper/build.sh
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}"
cargo +stable build --locked --profile paper --target "$target" -p stm-bench --bin paper \
    --features "$features"
cp "$CARGO_TARGET_DIR/$target/paper/paper" "$CARGO_TARGET_DIR/$target/paper/paper.map" "$dest/"
cargo +stable tree --locked --target "$target" --edges normal,no-proc-macro --prefix none \
    -p stm-bench --features "$features" > "$dest/runtime.txt"
cargo +stable tree --locked --target "$target" -e normal,build,features -f "{p} {f}" \
    -p stm-bench --features "$features" > "$dest/features.txt"
git diff --exit-code --quiet "$revision" -- crates Cargo.toml Cargo.lock bench/paper/build.sh
printf '%s\n' "$revision" > "$dest/revision"
(cd "$dest" && sha256sum paper paper.map revision features.txt runtime.txt > SHA256SUMS)
sha256sum Cargo.lock "$dest/paper" "$dest/paper.map"
# Publish only complete bundles. Existing readers resolve their immutable
# bundle once, before looking up either the executable or its metadata.
ln -s "$(basename "$dest")" "$dest.link"
mv -Tf "$dest.link" "target/paper/current-${1:-normal}"
