"""Replay the CLI on fixed inputs. No timing assertions or CPU setup."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import subprocess

BINARY = Path(os.environ.get("GRAPH_EVAL", Path(__file__).resolve().parent / "target/release/graph-eval"))
METHODS = ("seq", "staged", "mutex", "direct", "ss-auto", "ss-cell", "ss-identity", "tl2", "norec")
CASES = (
    ("social", "ring", 1, "discrete"),
    ("social", "star", 2, "continuous"),
    ("chain", "one", 0, "continuous"),
    ("branch", "many", 0, "continuous"),
)


def run(cpus, case, shape, prob, clock, size, method, batch):
    argv = [
        BINARY, "--case", case, "--shape", shape, "--prob", str(prob), "--clock", clock,
        "--workers", str(len(cpus)), "--cpus", ",".join(map(str, cpus)), "--seed", "17",
        "--size", str(size), "--method", method, "--batch", str(batch), "--verify", "--observe",
    ]
    record = json.loads(subprocess.check_output(argv, timeout=120))
    expected = dict(case=case, shape=shape, prob=prob, clock=clock, size=size,
                    method=method, workers=len(cpus), cpus=cpus, batch=batch,
                    seed=17, verify=True, observe=True, invariants=True)
    if any(record[k] != v for k, v in expected.items()):
        raise RuntimeError((expected, record))
    if record["attempts"] != record["committed"] + record["conflicts"]:
        raise RuntimeError(record)
    if sum(record["worker_commits"]) != record["committed"]:
        raise RuntimeError(record)
    if record["status"] == "retry_limit":
        if len(cpus) == 1 or record["retry_limits"] == 0 or record["failure"]["attempts"] != 8:
            raise RuntimeError(record)
    elif record["status"] != "ok" or record["ordered_prefix"] != record["drawn"]:
        raise RuntimeError(record)
    return record


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--cpus", required=True)
    parser.add_argument("--large", action="store_true", help="also test N=1024 and 16384")
    args = parser.parse_args()
    cpus = list(map(int, args.cpus.split(",")))
    if len(cpus) not in (1, 3, 5, 7) or len(set(cpus)) != len(cpus):
        parser.error("use a list of 1, 3, 5 or 7 distinct CPU indices")
    states = json.loads(subprocess.check_output([BINARY, "--transitions"], timeout=30))
    if states["states"] != len(states["rows"]) or states["states"] != 96:
        raise RuntimeError("incomplete state table")
    result = Counter()
    for size in ([64, 1024, 16384] if args.large else [64]):
        for case in CASES:
            baseline = run(cpus[:1], *case, size, "seq", 1024)
            result["ok"] += 1
            for workers in range(1, len(cpus) + 1, 2):
                if size > 64 and workers < len(cpus):
                    continue
                for method in METHODS[1:]:
                    if workers > 1 and method == "staged":
                        continue
                    record = run(cpus[:workers], *case, size, method, 1024)
                    result[record["status"]] += 1
                    if record["status"] == "ok":
                        for key in ("input_hash", "trace_hash", "requests", "outcomes",
                                    "state_hash", "observations", "final"):
                            if record[key] != baseline[key]:
                                raise RuntimeError((key, baseline, record))
    print(json.dumps({"states": states["states"], "runs": result}))


if __name__ == "__main__":
    main()
