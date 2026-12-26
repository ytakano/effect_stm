#!/usr/bin/env python3
"""Run the release executable on small, independent single-core CI fixtures."""

import argparse
import json
import os
import subprocess
from pathlib import Path

BINARY = Path(os.environ.get("HONEYCOMB_EVAL", Path(__file__).resolve().parent / "target/release/honeycomb-eval"))
METHODS = ("seq", "mutex", "fast", "ss-auto", "ss-cell", "ss-identity", "tl2", "norec", "upstream")


def check(condition, detail):
    if not condition:
        raise ValueError(detail)


def run(cpu, method, case, shape, dist, seed):
    args = [
        BINARY, "--case", case, "--shape", shape, "--distribution", dist,
        "--method", method, "--workers", "1", "--cpus", str(cpu),
        "--size", "4", "--seed", str(seed),
    ]
    row = json.loads(subprocess.check_output(args, timeout=30))
    check(row["invariants"] and row["cpus"] == [cpu], row)
    check(row["method"] == method and row["case"] == case, row)
    check(row["requests"] == row["changes"] + row["rejected"], row)
    check(row["attempts"] == row["requests"] and row["conflicts"] == 0, row)
    check(row["identity"] == (method == "ss-identity"), row)
    if method == "ss-auto":
        check(row["groups"] == 8193 and row["group_words"] == 16386, row)
    else:
        check(row["groups"] == row["group_words"] == 0, row)
    return row


def compare(cpu, case, shape, dist, seed, status):
    expected = None
    for method in METHODS:
        row = run(cpu, method, case, shape, dist, seed)
        check(row["status"] == status, row)
        signature = [row[key] for key in (
            "input_hash", "state_hash", "requests", "changes", "stale",
            "surface", "geometry", "passes",
        )]
        if case == "h2":
            check(len(row["quality"]) == 1 + row["passes"], row)
            if status == "unreached":
                check(row["passes"] == 5, row)
            for i, q in enumerate(row["quality"]):
                check(q["degenerate"] == 0 and 0 < q["min_angle"] <= q["p05"], row)
                hit = q["excess"] <= q["goal"]
                check(hit == (status != "unreached" and i == row["passes"]), row)
                signature.extend(q[k] for k in ("min_angle", "p05", "below", "flips", "excess"))
        elif dist == "disjoint":
            check(row["requests"] == row["changes"] and row["adjacent_overlap"] == 0, row)
        else:
            check(row["requests"] == 3 * 4**2 - 2 * 4, row)
        if expected is None:
            expected = signature
        check(signature == expected, (expected, row))
    print(json.dumps({"case": case, "shape": shape, "distribution": dist, "seed": seed,
                      "status": status, "methods": METHODS, "input_hash": expected[0],
                      "state_hash": expected[1], "requests": expected[2], "changes": expected[3]}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cpu", type=int)
    args = parser.parse_args()
    for distribution in ("uniform", "hot", "disjoint"):
        compare(args.cpu, "h1", "jitter", distribution, 7, "ok")
    compare(args.cpu, "h2", "regular", "adaptive", 7, "initial")
    compare(args.cpu, "h2", "jitter", "adaptive", 7, "ok")
    compare(args.cpu, "h2", "jitter", "adaptive", 11, "unreached")
