#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
case "${1-}" in
    smoke|preflight|run|resume|verify|summarize)
        cargo +stable build --release -p stm-bench --features stamp --locked
        ;;
esac
exec python3 -B bench/stamp/runner.py "$@"
