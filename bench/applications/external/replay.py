"""Require exact reproduction of all SS-auto G3 samples by a frozen graph-eval."""

import argparse
from concurrent.futures import ProcessPoolExecutor
import json
import os
from pathlib import Path
import tempfile

from collect import BLOCK, GRAPH, executables, gather, sha
from models import require


def replay_on_cpu(task):
    cpu, jobs, folder, graph, tmp = task
    os.sched_setaffinity(0, {cpu})
    count = 0
    for job, start in jobs:
        name = f'{job["id"]:02}-{start:04}.json'
        actual = tmp / name
        gather(job, start, graph, actual)
        before = json.loads((folder / name).read_text())
        after = json.loads(actual.read_text())
        # Worker placement may change. Everything about the sampled trajectory
        # including the first-event time and all observations must match.
        before.pop("cpu")
        after.pop("cpu")
        require(before == after, f"SS-auto replay differs in {name}")
        count += len(after["samples"])
    return count


def binding(out, graph):
    m = json.loads((out / "manifest.json").read_text())
    actual = executables(graph)
    frozen = actual["graph-eval"]
    original = m["hashes"]["graph-eval"]
    require(dict(actual, **{"graph-eval": original}) == m["hashes"], "external code changed")
    files = ("manifest.json", "eligibility.json", "runs.jsonl", "summary.csv", "report.html")
    return dict(graph_sha256=frozen, original_graph_sha256=original,
                artifacts={k: sha(out / k) for k in files}, external=actual)


def replay(out, graph, verify, destination):
    from check import generate
    generate(out, verify=True)
    m = json.loads((out / "manifest.json").read_text())
    current = binding(out, graph)
    tasks = [(j, offset) for j in m["jobs"] if j["method"] == "ss-auto"
             for offset in range(0, j["samples"], BLOCK)]
    count = len(tasks) * BLOCK
    if verify:
        previous = json.loads(destination.read_text())
        require(previous["binding"] == current and previous["trajectories"] == count
                and previous["matched"] == count and previous["mismatches"] == 0,
                "replay evidence mismatch")
        print("verified binding", current["graph_sha256"], count, "trajectories")
        return
    require(not destination.exists(), "preserve existing replay evidence")
    cpus = sorted(os.sched_getaffinity(0))
    folder = out / "checks" / "blocks"
    with tempfile.TemporaryDirectory() as tmp:
        assignments = [(cpu, tasks[i::len(cpus)], folder, graph.resolve(), Path(tmp))
                       for i, cpu in enumerate(cpus)]
        with ProcessPoolExecutor(len(cpus)) as pool:
            matched = sum(pool.map(replay_on_cpu, assignments))
    require(binding(out, graph) == current and matched == count, "binding or count changed")
    evidence = dict(binding=current, cpus=cpus, trajectories=count, matched=matched,
                    mismatches=0)
    with destination.open("x") as f:
        json.dump(evidence, f, sort_keys=True, indent=2)
        f.write("\n")
    print("matched", current["graph_sha256"], matched, "trajectories")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("distribution", type=Path)
    p.add_argument("--graph", type=Path, default=GRAPH)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--verify", action="store_true", help="check the saved binding without sampling")
    a = p.parse_args()
    os.environ["OPENBLAS_NUM_THREADS"] = os.environ["OMP_NUM_THREADS"] = "1"
    replay(a.distribution, a.graph, a.verify, a.out)
