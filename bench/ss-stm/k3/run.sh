#!/bin/sh
# Run from the repository root and keep the archived observations untouched.
set -eu
if [ "$#" -ne 1 ] && { [ "$#" -ne 3 ] || [ "$2" != "--workers" ]; }; then
    echo "usage: sh bench/ss-stm/k3/run.sh NEW_OUTPUT_DIRECTORY [--workers P1,P2,...]" >&2
    exit 2
fi
out=$1
shift
mkdir "$out"
mkdir "$out/raw"
cargo +stable build --release --locked -p stm-bench --features ss-stm --example k3_focus \
    --message-format=json-render-diagnostics > "$out/build.jsonl"
exe=$(python3 -c '
import json, sys
paths = [r["executable"] for r in map(json.loads, sys.stdin)
         if r["reason"] == "compiler-artifact" and r["target"]["kind"] == ["example"]
         and r["target"]["name"] == "k3_focus" and r["executable"]]
if len(paths) != 1:
    sys.exit("expected exactly one k3_focus executable")
print(paths[0])
' < "$out/build.jsonl")
shasum -a 256 "$exe" > "$out/release.sha256"
"$exe" --plan "$@" > "$out/plan.csv"
for action in speed0 latency0 latency1 speed1 speed2 latency2 latency3 speed3; do
    series=${action%?}
    launch=${action#"$series"}
    echo "Running $series $launch"
    "$exe" "$series" "$launch" "$@" > "$out/raw/$action.csv"
done
shasum -a 256 -c "$out/release.sha256"
python3 -B bench/ss-stm/k3/summarize.py "$out" "$@"
