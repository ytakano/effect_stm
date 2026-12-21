#!/bin/sh
# Run from the repository root. Keep instrumentation out of timing builds.
set -eu
src="$PWD/bench/opt/pins2"
out=${1:?specify a new probe directory}
mkdir "$out"
for name in base pins
do
    dir="$out/$name"
    mkdir "$dir"
    git archive cf691ff Cargo.toml Cargo.lock crates bench | tar -x -C "$dir"
    if [ "$name" = pins ]; then
        patch -d "$dir" -p1 --fuzz=0 < "$src/pins.patch"
    fi
    (
        cd "$dir"
        cat "$src/inject.rs" >> crates/stm-host/src/lib.rs
        mkdir -p crates/stm-host/examples
        cp "$src/pins_probe.rs" crates/stm-host/examples/
        cargo +stable build --locked --release -p stm-host --features version64 --example pins_probe
        exe=target/release/examples/pins_probe
        sha256sum "$exe" > probe.sha256
        "$exe" "$name" > counts.csv
        cat counts.csv
    )
done
