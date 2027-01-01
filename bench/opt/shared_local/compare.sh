#!/bin/bash
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
src=$PWD/bench/opt/shared_local
work=$(mktemp -d)
echo "work=$work"
for version in before migrated; do
    rev=4cd0d6c09ee2afd7c40f5efa515fccee0c44b640
    if [ "$version" = migrated ]; then rev=${NEW_REV:-HEAD}; fi
    dir=$work/$version
    mkdir "$dir"
    git archive "$rev" Cargo.toml Cargo.lock crates docs | tar -xC "$dir"
    tests=$dir/crates/stm-conformance/tests
    cp "$src/compare.rs" "$src/fixtures.inc" "$tests/"
    cp "$src/$version.inc" "$tests/declarations.inc"
    (
        cd "$dir"
        cargo +stable test --locked -p stm-conformance --test compare -- --nocapture |
            grep '^case ' > "$work/$version.txt"
    )
done
diff -u "$work/before.txt" "$work/migrated.txt"
wc -l "$work/migrated.txt"
