"""Reproduce OPT6 precision and candidate decisions from verified, paired runs."""
import argparse
from collections import Counter, defaultdict
import csv
from fractions import Fraction
from itertools import product
import json
from math import comb
from pathlib import Path

from . import decision, run as fixed
from .precision import CPUS, SEGMENT, check_environment, jobs, load, require, seg, sha256

FIELDS = ["store", "bits", "backend", "workload", "workers", "limit", "metric"]
FIXED = {("throughput", "throughput_ratio"): "rate",
         ("throughput", "success_delta_pp"): "success_pp",
         ("latency", "success_delta_pp"): "latency_success_pp",
         ("latency", "committed_p99_ratio"): "p99",
         ("latency", "committed_p99_delta_ns"): "delta_ns"}


def expected(kind):
    if kind == "fixed":
        yield from product([kind], [32, 64],
                           ["global-try", "tl2-bounded", "norec-bounded"],
                           decision.WORKLOADS, [1, 2], [1, 8], FIXED.values())
        return
    for backend in seg.BACKENDS:
        bits = 0 if backend == "global-try" else (64 if backend.endswith("-64") else 32)
        name = backend.removesuffix("-64")
        yield from product([kind], [bits], [name], ["sum", "replace_pair"],
                           [1, 2], [1, 8], FIXED.values())
        phases = seg.PHASES[:-1] if not bits else seg.PHASES
        yield from product(["management"], [bits], [name], phases, [1], [1, 8], ["p99", "delta_ns"])


def segment_pairs(pair):
    for key, left in pair["base"].items():
        backend, op, workers, limit = key
        right = pair["candidate"][key]
        bits = 0 if backend == "global-try" else (64 if backend.endswith("-64") else 32)
        managed = op in seg.PHASES
        group = ("management" if managed else "segmented", bits,
                 backend.removesuffix("-64"), op, workers, limit)
        if not managed:
            yield (*group, "rate"), seg.change("ratio", left["throughput"], right["throughput"])
            for metric, label in (("success_rate", "success_pp"),
                                  ("latency_success_rate", "latency_success_pp")):
                yield (*group, label), 100 * (right[metric] - left[metric])
        field = "p99_ns" if managed else "success_p99_ns"
        for series, label in (("ratio", "p99"), ("difference", "delta_ns")):
            yield (*group, label), seg.change(series, left[field], right[field])


def fixed_pairs(pair, seed):
    for group, row in fixed.pairs(pair["base"], pair["candidate"], seed):
        mode, bits, _, writer_bits, backend, workload, workers, limit, operation, metric = group
        require(writer_bits is None, "unexpected writer ID width in the three-backend suite")
        require(row[1] == seed, "seed")
        if operation == "all" and (mode, metric) in FIXED:
            yield ("fixed", bits, backend, workload, workers, limit, FIXED[mode, metric]), row[-1]


def extract(root, out, meta):
    samples = defaultdict(dict)
    common = None
    builds = {}
    pair = {}
    for name, axes, seed, side in jobs(meta):
        path = root / name
        if axes:
            manifest = json.loads((path / "manifest.json").read_text())
            digest = meta["builds"][side]["sha256"]
            context = fixed.conditions(manifest, digest, CPUS)
            require(fixed.reviewed(manifest, digest) and manifest["mode"] == axes[2]
                    and manifest["source_sha256"] == sha256(path.with_suffix(".toml"))
                    and builds.setdefault(side, manifest["build_id"]) == manifest["build_id"], "manifest")
            pair[side] = fixed.operations(path, manifest, axes[1], out / name)
        else:
            with path.open() as f:
                context = json.loads(f.readline())["programs"]
                f.seek(0)
                pair[side] = seg.validate_rows(map(json.loads, f), seed, dict(SEGMENT, programs=context),
                                               SEGMENT["samples"])
        if common is None:
            common = context
        require(common == context, "conditions or programs")
        if len(pair) == 2:
            for key, value in (fixed_pairs(pair, seed) if axes else segment_pairs(pair)):
                require(seed not in samples[key], "duplicate sample")
                samples[key][seed] = value
            pair.clear()
    require(samples.keys() == set(expected(meta["kind"])), "missing or extra conditions")
    with (out / "pairs.csv").open("x", newline="") as f:
        writer = csv.writer(f)
        writer.writerow([*FIELDS, *range(1, 13)])
        for key, rows in sorted(samples.items()):
            require(rows.keys() == set(range(13)), "incomplete seeds")
            writer.writerow([*key, *("NA" if rows[i] is None else rows[i] for i in range(1, 13))])
    proof = dict(root=str(root.resolve()), pairs=sha256(out / "pairs.csv"),
                 metadata=sha256(root / "metadata.json"), records=sha256(root / "records.json"),
                 context=common)
    (out / "verified.json").write_text(json.dumps(proof, indent=2))


def interval(ordered):
    # Largest k for which two Bin(n, 1/2) tails through k-1 sum to at most .05.
    n = len(ordered)
    bounds = None, None
    tail = 0
    for i in range(n // 2):
        tail += comb(n, i)
        if 40 * tail > 2**n:
            break
        bounds = ordered[i], ordered[-1-i]
    return bounds


def rule(name, key):
    store, _, backend, workload, _, _, metric = key
    if metric == "delta_ns":
        return None, None
    if metric == "p99":
        return "max", Fraction("1.05")
    if metric.endswith("_pp"):
        return "min", Fraction(-1)
    target = ((name in ("pins", "combined") and store == "segmented"
               and backend == "tl2-bounded" and workload == "replace_pair")
              or (name in ("dsl", "generator", "combined") and workload == "array-sum8")
              or (name == "mask" and workload in ("array-sum8", "list8")))
    return ("target", Fraction("1.05")) if target else ("min", Fraction("0.97"))


def evaluate(name, key, values):
    ordered = sorted(x for x in values if x is not None)
    low, high = interval(ordered)
    n, missing, q1, median, q3, iqr, *_ = fixed.summary(key[-1], values)
    op, bound = rule(name, key)
    if not op:
        status = "info"
    elif missing or low is None:
        status = "missing"
    elif (high < bound if op != "max" else low > bound):
        status = "fail"
    elif (low < bound if op != "max" else high > bound):
        status = "uncertain"
    else:
        status = "pass"
    outside = None if not op or missing else (median > bound if op == "max" else median < bound)
    return n, missing, q1, median, q3, iqr, low, high, op, bound, outside, status


def read_verified(directory):
    proof = json.loads((directory / "verified.json").read_text())
    root = Path(proof["root"])
    meta = load(root)
    require(proof["metadata"] == sha256(root / "metadata.json")
            and proof["records"] == sha256(root / "records.json")
            and proof["pairs"] == sha256(directory / "pairs.csv"), "changed series")
    data = {}
    with (directory / "pairs.csv").open() as f:
        reader = csv.reader(f)
        require(next(reader) == FIELDS + list(map(str, range(1, 13))), "header")
        for store, bits, backend, workload, workers, limit, metric, *values in reader:
            key = store, int(bits), backend, workload, int(workers), int(limit), metric
            require(key not in data and len(values) == 12, "duplicate or incomplete pair")
            data[key] = [None if v == "NA" else Fraction(v) for v in values]
    require(data.keys() == set(expected(meta["kind"])), "condition set")
    return meta, data, proof["context"]


def report(first, second, out):
    meta, samples, context = read_verified(first)
    name = meta["comparison"]
    require(not meta["second"] and (second or name == "aa"), "first series or repeat missing")
    if second:
        other, extra, control = read_verified(second)
        check_environment(meta["environment"], other["environment"])
        require(other["second"] and context == control and all(meta[k] == other[k]
                for k in ("kind", "comparison", "hashes", "builds")), "incompatible repeat")
        for key in samples:
            samples[key].extend(extra[key])
    counts = defaultdict(Counter)
    with out.open("x", newline="") as f:
        writer = csv.writer(f)
        writer.writerow([*FIELDS, "n", "missing", "q1", "median", "q3", "iqr", "low", "high",
                         "rule", "threshold", "median_outside", "interval"])
        for key, values in sorted(samples.items()):
            row = evaluate(name, key, values)
            fixed.write_row(writer, (*key, *row))
            if row[-1] != "info":
                count = counts[key[0], key[-1], row[-4]]
                count[row[-1]] += 1
                count["outside"] += int(bool(row[-2]))
    print(name, meta["kind"], *meta["hashes"], sha256(out))
    for key, count in sorted(counts.items()):
        print(*key, dict(count))
    if name == "aa":
        return "precision only"
    return "timing passed" if all(not (set(c) - {"pass", "outside"}) for c in counts.values()) else "withhold"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("first", type=Path)
    parser.add_argument("second", type=Path, nargs="?")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    print(report(args.first, args.second, args.out))
