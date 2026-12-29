#!/bin/sh
# Invoke in the reconstructed tree with a fresh output directory.
set -eu
mkdir "$1"
dir=$(realpath "$1")
install -m 755 "$(dirname "$0")/link.py" "$dir/cc"
cargo +stable build --locked -p stm-bench --features first-study --release \
  --config "target.x86_64-unknown-linux-gnu.linker='$dir/cc'" \
  --target-dir "$dir/build" --bin stm-bench --example ss_search
rustc +stable -Vv > "$dir/rustc.txt"
cargo +stable tree --locked -p stm-bench --features first-study --edges features > "$dir/features.txt"
