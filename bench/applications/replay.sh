#!/bin/bash
# Check the recorded campaign without launching another performance trial.
set -euo pipefail
id=hx90-app-02
base=bench/applications
ext="$base/external"
py=target/g3/mod-env/bin/python
g3=results/applications/g3-20261226/graph
sha256sum --check --quiet "$base/$id.sha256"
for stage in smoke batch verify memory pilot full diagnostic
do
    python3 -B -m bench.applications.campaign "$id" "$stage" replay
done
"$py" -B "$ext/rates.py" "$g3/checks/rates.json" --verify
"$py" -B "$ext/check.py" verify "$g3"
"$py" -B "$ext/replay.py" "$g3" --graph target/application-build/release/graph-eval \
    --out "$g3/checks/replay.json" --verify
python3 -B -m bench.applications.first_event "$g3" | cmp - results/applications/validation/first-event.json
python3 -B -m bench.applications.locality verify
for stage in verify pilot full
do
    python3 -B -m bench.applications.pipeline "$stage" replay
done
python3 -B -m bench.applications.overhead --verify
python3 -B -m bench.applications.overview --verify
python3 -B -c 'from bench.applications.plan import render;print(render(),end="")' | cmp - docs/application_evaluation.html
echo PASS
