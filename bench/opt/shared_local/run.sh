#!/bin/bash
set -euo pipefail
root=$(git rev-parse --show-toplevel)
cd "$root"
src=$root/bench/opt/shared_local
work=$(mktemp -d)
echo "work=$work"
if [ "$#" -eq 0 ]; then set -- before after typed; fi
for version in "$@"; do
    dir=$work/$version
    case "$version" in
        before)
            mkdir "$dir"
            git archive 4cd0d6c09ee2afd7c40f5efa515fccee0c44b640 Cargo.toml Cargo.lock crates | tar -xC "$dir"
            ;;
        after|typed)
            mkdir "$dir"
            if [ -n "${NEW_REV:-}" ]; then
                git archive "$NEW_REV" Cargo.toml Cargo.lock crates | tar -xC "$dir"
            else
                tar --exclude=target -cf - Cargo.toml Cargo.lock crates | tar -xC "$dir"
            fi
            ;;
        *) exit 2 ;;
    esac
    if [ "$version" = typed ]; then
        example=$dir/crates/stm/examples
        mkdir -p "$example"
        cp "$src/typed.rs" "$src/timing.rs" "$example/"
        (
            cd "$dir"
            cargo +stable build --locked --release --manifest-path crates/stm/Cargo.toml --example typed --target-dir target
            taskset -c "${CPU:-4}" target/release/examples/typed | tee samples.txt
        )
        continue
    fi
    example=$dir/crates/effect-stm/examples
    cp "$src/timing.rs" "$example/"
    cp "$src/probe.rs" "$example/shared_local_probe.rs"
    cp "$src/fixtures.inc" "$example/"
    cp "$src/$version.inc" "$example/declarations.inc"
    (
        cd "$dir"
        cargo +stable build --locked --release -p effect-stm --example shared_local_probe --target-dir target
        binary=target/release/examples/shared_local_probe
        nm -SC "$binary" > symbols.txt
        objdump -Cd "$binary" > assembly.txt
        grep "shared_local_probe::.*::run::" symbols.txt
        grep -A7 "^0.*<.*shared_local_probe::.*::run::.*>:$" assembly.txt
        taskset -c "${CPU:-4}" "$binary" | tee samples.txt
    )
done
