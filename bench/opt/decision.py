"""Count OPT5 timing criteria in a full, previously verified comparison."""
import argparse
import csv
from fractions import Fraction
import hashlib
import io
from itertools import product
import json
from pathlib import Path
import sys

if __package__:
    from . import run as fixed
    from .segmented import run as segmented
else:
    import run as fixed
    from segmented import run as segmented

CANDIDATES = ("mask", "ordered", "sort", "pins-fixed", "pins-segmented")
WORKLOADS = "read8 private-inc hot-inc transfer mixed bit-flip ring array-sum8 list8".split()
FIXED = {("throughput", "throughput_ratio"): "rate",
         ("throughput", "success_delta_pp"): "success_drop_throughput",
         ("latency", "success_delta_pp"): "success_drop_latency",
         ("latency", "committed_p99_ratio"): "p99_increase"}
SEGMENTED = {("ratio", "throughput"): "rate",
             ("difference", "success_rate"): "success_drop_throughput",
             ("difference", "latency_success_rate"): "success_drop_latency",
             ("ratio", "success_p99_ns"): "p99_increase"}
MANAGEMENT = ("ratio", "p99_ns")


def check_metadata(root, pins):
    meta = json.loads((root / "metadata.json").read_text())
    if pins:
        if (meta["requests"], meta["cpus"], meta["control_cpu"], meta["management_cpu"]) != (
                4096, [0, 2], 4, 0):
            raise ValueError("unexpected segmented settings")
        sources = [meta["builds"][side]["sources_sha256"] for side in segmented.SIDES]
        if sources[0] == sources[1]:
            raise ValueError("identical segmented sources")
        for row, (seed, side) in zip(meta["runs"], segmented.schedule(), strict=True):
            path = root / f"{seed:02}-{side}.jsonl"
            if (row["seed"], row["side"], row["sha256"]) != (seed, side, fixed.sha256(path)):
                raise ValueError(f"wrong order or digest for {path}")
        for side in segmented.SIDES:
            if fixed.sha256(root / side / "driver") != meta["builds"][side]["binary_sha256"]:
                raise ValueError("wrong segmented binary")
        hashes = tuple(meta["builds"][side]["binary_sha256"] for side in segmented.SIDES)
    else:
        fixed.validate(meta)
        if (meta["cpus"] != [4, 0, 2] or meta["rounds"] != 6
                or any(meta[k] != v for k, v in fixed.AXES.items())):
            raise ValueError("partial or nonstandard fixed run")
        for side in fixed.SIDES:
            binary = meta["binaries"][side]
            digest = fixed.sha256(root / side / "stm-bench")
            receipt = root / side / f"stm-bench.{digest}.g05.json"
            if (binary["receipt"] is not True or binary["sha256"] != digest
                    or not fixed.reviewed({"g05": json.loads(receipt.read_text())}, digest)):
                raise ValueError(f"missing G05 approval for {side}")
        hashes = tuple(meta["binaries"][side]["sha256"] for side in fixed.SIDES)
    if hashes[0] == hashes[1]:
        raise ValueError("identical binaries")
    return hashes


def target(name, backend, workload):
    return ((name == "mask" and workload in ("read8", "array-sum8", "list8"))
            or (name == "ordered" and workload == "array-sum8")
            or (name == "sort" and backend == "tl2-bounded" and workload == "transfer")
            or (name == "pins-segmented" and workload == "replace_pair"
                and backend in ("tl2-bounded", "tl2-bounded-64")))


def passes(row, metric, pins):
    median = Fraction(row["median_exact"] if pins else row["median"])
    if pins and str(float(median)) != row["median"]:
        raise ValueError("inconsistent median")
    minimum = "-0.01" if pins else "-1"
    if metric.endswith("p99_increase"):
        limit = Fraction("1.05")
        passed = median <= limit
    else:
        limit = Fraction({"target_met": "1.05", "other_below_min": "0.97"}.get(metric, minimum))
        passed = median >= limit
    if pins:
        return passed
    # At a rounded boundary use the runner's test on the exact fraction.
    flag = row["target" if metric == "target_met" else "guard"]
    if flag not in ("True", "False") or (median != limit and flag != str(passed)):
        raise ValueError(f"disabled threshold or inconsistent flag for {metric}")
    return flag == "True"


def count(rows, name):
    pins = name == "pins-segmented"
    metrics = SEGMENTED if pins else FIXED
    if pins:
        stores = [(backend, None) for backend in segmented.BACKENDS]
        workloads = ("replace_pair", "sum")
    else:
        stores = product(("global-try", "tl2-bounded", "norec-bounded"), ("32", "64"))
        workloads = WORKLOADS
    expected = set(product(stores, workloads, ("1", "2"), ("1", "8"), metrics))
    counts = {metric: [0, 0, 0, 0] for metric in
              ("target_met", "other_below_min", *metrics.values()) if metric != "rate"}
    if pins:
        expected.update((store, phase, "1", limit, MANAGEMENT)
                        for store, phase, limit in product(stores, segmented.PHASES, ("1", "8"))
                        if (store[0], phase) != ("global-try", "reclaim"))
        metrics = {**metrics, MANAGEMENT: "management_p99_increase"}
        counts["management_p99_increase"] = [0, 0, 0, 0]
    for row in rows:
        backend, op = row["backend"], row["operation"]
        scope = row["series" if pins else "mode"], row["metric"]
        if scope not in metrics or (not pins and op != "all"):
            continue
        workload = op if pins else row["workload"]
        width = None if pins else row["version_bits"]
        if not pins and row["writer_id_bits"] != "NA":
            raise ValueError("unexpected writer ID width")
        if not pins and row["backend_version_bits"] != ("NA" if backend == "global-try" else width):
            raise ValueError("inconsistent version width")
        key = (backend, width), workload, row["workers"], row["max_attempts"], scope
        if key not in expected:
            raise ValueError(f"duplicate or unexpected condition {key}")
        expected.remove(key)
        metric = metrics[scope]
        if metric == "rate":
            metric = "target_met" if target(name, backend, workload) else "other_below_min"
        counter = counts[metric]
        counter[1] += 1
        n, missing = int(row["n"]), int(row["missing" if pins else "na"])
        if n < 0 or missing < 0 or n + missing != 12:
            raise ValueError(f"wrong pair count for {key}")
        if missing:
            counter[2] += 1
            counter[3] += missing
            continue
        passed = passes(row, metric, pins)
        counter[0] += passed if metric == "target_met" else not passed
    if expected:
        raise ValueError(f"missing {len(expected)} decision rows")
    return counts


def report(directory, candidate, output):
    hashes = check_metadata(directory, candidate == "pins-segmented")
    summary = (directory / "summary.csv").read_bytes()
    counts = count(csv.DictReader(io.StringIO(summary.decode())), candidate)
    writer = csv.writer(output)
    writer.writerow(("candidate", "base_sha256", "candidate_sha256", "summary_sha256",
                     "metric", "count", "total", "missing", "missing_pairs"))
    digest = hashlib.sha256(summary).hexdigest()
    for metric, values in counts.items():
        writer.writerow((candidate, *hashes, digest, metric, *values))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", choices=CANDIDATES)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    report(args.directory, args.candidate, sys.stdout)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, ArithmeticError, OSError) as error:
        raise SystemExit(f"invalid comparison: {error}") from error
