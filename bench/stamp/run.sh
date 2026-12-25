#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
features=stamp
for arg do
    if [ "$arg" = --version-groups ]; then features=stamp,version-groups; fi
done
case "${1-}" in
    smoke|preflight|run|resume|verify|summarize)
        cargo +stable build --release -p stm-bench --features "$features" --locked
        ;;
esac
exec python3 -B bench/stamp/runner.py "$@"
