"""Pair fixed-store SeqCst smoke runs. Each measured round contributes two seeds."""
import argparse
import csv
from collections import defaultdict
from fractions import Fraction
import hashlib
from itertools import product
import json
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

BENCH = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(BENCH))
from version_width import indexed, placement

AXES = dict(suites=["smoke", "smoke-extended"], widths=[32, 64], modes=["throughput", "latency"])
SIDES = ("base", "candidate")
GROUP = ("mode", "version_bits", "backend_version_bits", "writer_id_bits", "backend", "workload",
         "workers", "max_attempts", "operation", "metric")
SAME = ("mode", "version_bits", "backend_version_bits", "writer_id_bits", "backend", "backend_config",
        "workload", "workers", "max_attempts", "seed", "run_order", "program_hash",
        "input_hash", "requests", "read_cap", "write_cap", "instruction_budget")
LIMITS = dict(target="1.05", throughput_min="0.97", success_min_pp="-1", p99_max="1.05")
TERMINALS = ("committed", "retry_limit", "would_block")


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def snapshot(path, directory):
    path = path.resolve(strict=True)
    directory.mkdir()
    binary = directory / "stm-bench"
    shutil.copy2(path, binary)
    digest = sha256(binary)
    receipt = path.with_name(f"stm-bench.{digest}.g05.json")
    if receipt.exists():
        shutil.copy2(receipt, directory)
    return dict(source=str(path), sha256=digest, receipt=receipt.exists())


def configuration(suite, width, mode):
    suffix = f"-{width}"
    source = (BENCH / f"{suite}{suffix}.toml").read_text()
    if mode == "latency":
        source = source.replace('"throughput"', '"latency"').replace(
            "requests_per_worker = 1000", "requests_per_worker = 100")
    return source


def process(binary, directory, config, cpus, log, tables):
    commands = [["verify", directory], ["summarize", directory]]
    if tables == directory:
        commands.insert(0, ["run", "--config", config, "--out", directory,
                            "--control-cpu", str(cpus[0]), "--worker-cpus", f"{cpus[1]},{cpus[2]}"])
    else:
        commands[-1].extend(["--out", tables])
    for args in commands:
        print(binary, *args, file=log, flush=True)
        subprocess.run([binary, *args], stdout=log, stderr=subprocess.STDOUT, check=True)


def conditions(manifest, digest, cpus):
    env = placement(manifest["environment"])
    build = manifest["build"]
    if (manifest["schema_version"] != 8 or manifest["config"]["writer_id_bits"] is not None
            or not env["explicit"] or [env["control"]["id"], *(c["id"] for c in env["cpus"])] != cpus
            or not build["version64"] or not build["version32"] or build["diagnostic"] or build["binary_sha256"] != digest):
        raise ValueError("different placement or executable")
    # Revisions and code generators may change. Keep compiler flags and TIR fixed.
    flags = [s for s in build["conditions"].splitlines() if not s.startswith("revision=")]
    if 'PROFILE="release"' not in flags or 'OPT_LEVEL="3"' not in flags:
        raise ValueError("expected optimized release binaries")
    return env, flags, build["input_generator"], build["transactions"]


def reviewed(manifest, digest):
    audit = manifest.get("g05") or {}
    return (audit.get("result") == "pass" and audit.get("binary_sha256") == digest
            and audit.get("hashes", {}).get("stm-bench") == digest)


def operations(directory, manifest, width, tables):
    with (directory / "runs.jsonl").open() as stream:
        runs = indexed(map(json.loads, stream), width)
    by_id = {row["run_id"]: row for row in runs.values()}
    if not runs or list(by_id) != manifest["schedule"]["rows"] or len(runs) != len(by_id):
        raise ValueError(f"incomplete local schedule in {directory}")
    kinds = defaultdict(set)
    for item in manifest["expected_terminals"]:
        kinds[item["workload"]].add(item["operation"])
    expected = {(key, op) for key, row in by_id.items() for op in kinds[row["workload"]] | {"all"}}
    data = {}
    with (tables / "paired.csv").open(newline="") as stream:
        for op in csv.DictReader(stream):
            key = op["run_id"], op["operation"]
            run = by_id[key[0]]
            writer = run["writer_id_bits"]
            if (key not in expected or key in data or op["input_hash"] != run["input_hash"]
                    or op["writer_id_bits"] != ("NA" if writer is None else str(writer))
                    or (key[1] == "all" and any(Fraction(op[k]) != run[k] for k in ("requests", "commits")))):
                raise ValueError(f"duplicate or inconsistent operation {key}")
            data[key] = run, op
    if data.keys() != expected:
        raise ValueError(f"missing operations in {directory}")
    return data


def metrics(mode, a, b):
    # Recompute rates from integer counts and elapsed time, not rounded CSV rates.
    def divide(x, y):
        return x / y if x is not None and y else None

    def difference(x, y):
        return y - x if x is not None and y is not None else None

    q, r = [Fraction(op["requests"]) for _, op in (a, b)]
    if q != r:
        raise ValueError("different operation counts")
    c, d = [Fraction(op["commits"]) for _, op in (a, b)]
    x, y = divide(c * 100, q), divide(d * 100, q)
    yield "success_delta_pp", x, y, difference(x, y)
    if mode == "throughput":
        x, y = c * 10**9 / a[0]["elapsed_ns"], d * 10**9 / b[0]["elapsed_ns"]
        yield "throughput_ratio", x, y, divide(y, x)
    else:
        for label in TERMINALS:
            key = f"{label}_p99_ns"
            x, y = [None if op[key] == "NA" else Fraction(op[key]) for _, op in (a, b)]
            yield f"{label}_p99_delta_ns", x, y, difference(x, y)
            yield f"{label}_p99_ratio", x, y, divide(y, x)


def pairs(base, candidate, round_number):
    if not base or base.keys() != candidate.keys():
        raise ValueError("missing peer")
    for key, a in base.items():
        b = candidate[key]
        row = a[0]
        if any(row[k] != b[0][k] for k in SAME):
            raise ValueError(f"different measurement conditions for {key}")
        for metric, left, right, value in metrics(row["mode"], a, b):
            group = (*[row[k] for k in GROUP[:-2]], key[1], metric)
            yield group, (round_number, row["seed"], key[0], row["input_hash"],
                          row["program_hash"], left, right, value)


def summary(metric, values):
    samples = sorted(x for x in values if x is not None)
    n = len(samples)

    def quartile(index):
        lo, rem = divmod((n - 1) * index, 4)
        return samples[lo] + (samples[lo + bool(rem)] - samples[lo]) * rem / 4

    q1, median, q3, iqr, target, guard = (None,) * 6
    if n:
        q1, median, q3 = map(quartile, (1, 2, 3))
        iqr = q3 - q1
        if n != len(values):
            return n, len(values) - n, q1, median, q3, iqr, None, None
        if metric == "throughput_ratio":
            target = median >= Fraction(LIMITS["target"])
            guard = median >= Fraction(LIMITS["throughput_min"])
        elif metric == "success_delta_pp":
            guard = median >= Fraction(LIMITS["success_min_pp"])
        elif metric.endswith("_p99_ratio"):
            guard = median <= Fraction(LIMITS["p99_max"])
    return n, len(values) - n, q1, median, q3, iqr, target, guard


def write_row(writer, fields):
    writer.writerow("NA" if v is None else f"{float(v):.9f}" if isinstance(v, Fraction) else v
                    for v in fields)


def validate(meta):
    for name, choices in AXES.items():
        items = meta[name]
        if not items or len(set(items)) != len(items) or not set(items) <= set(choices):
            raise ValueError(f"empty, duplicate or unknown {name}")
    cpus = meta["cpus"]
    if (len(cpus) != 3 or len(set(cpus)) != 3 or meta["rounds"] < 1
            or meta["warmup_rounds"] != 1 or meta["seeds"] != [11, 29]
            or meta["first_side"] != [SIDES[i % 2] for i in range(meta["rounds"])]
            or meta["limits"] != LIMITS):
        raise ValueError("invalid CPU placement, schedule or thresholds")


def prepare(args):
    meta = dict(cpus=[args.control_cpu, *map(int, args.worker_cpus.split(","))],
                rounds=args.rounds, warmup_rounds=1, limits=LIMITS, seeds=[11, 29],
                first_side=[SIDES[i % 2] for i in range(args.rounds)],
                **{name: getattr(args, name) for name in AXES})
    validate(meta)
    args.out.mkdir(parents=True)
    meta["binaries"] = {side: snapshot(getattr(args, side), args.out / side) for side in SIDES}
    (args.out / "metadata.json").write_text(json.dumps(meta, indent=2) + "\n")
    return meta


def compare(root, out, meta):
    replay = root != out
    validate(meta)
    binaries = meta["binaries"]
    for side in SIDES:
        if sha256(root / side / "stm-bench") != binaries[side]["sha256"]:
            raise ValueError(f"wrong {side} binary")
    samples = defaultdict(list)
    builds = {}
    common = None
    eligible = meta["rounds"] == 6 and all(meta[k] == v for k, v in AXES.items())
    rounds = range(meta["rounds"] + 1)
    with (out / "commands.log").open("w") as log, (out / "paired.csv").open("w", newline="") as f:
        writer = csv.writer(f)
        writer.writerow((*GROUP, "round", "seed", "run_id", "input_hash", "program_hash",
                         "base", "candidate", "value"))
        for suite, width, mode in product(meta["suites"], meta["widths"], meta["modes"]):
            prefix = root / f"{suite}-{width}-{mode}"
            config = prefix.with_suffix(".toml")
            source = configuration(suite, width, mode)
            if replay:
                if (config.read_text() != source
                        or set(prefix.iterdir()) != {prefix / f"{i:02d}" for i in rounds}):
                    raise ValueError(f"wrong configuration or rounds in {prefix}")
            else:
                config.write_text(source)
            digest = sha256(config)
            for i in rounds:
                data = {}
                parent = prefix / f"{i:02d}"
                if replay:
                    if set(parent.iterdir()) != {parent / side for side in SIDES}:
                        raise ValueError(f"wrong peers in {parent}")
                else:
                    parent.mkdir(parents=True)
                for side in SIDES if i % 2 else reversed(SIDES):
                    directory = parent / side
                    with TemporaryDirectory() as temp:
                        tables = Path(temp) / "tables" if replay else directory
                        process(root / side / "stm-bench", directory, config, meta["cpus"], log, tables)
                        manifest = json.loads((directory / "manifest.json").read_text())
                        current = conditions(manifest, binaries[side]["sha256"], meta["cpus"])
                        eligible &= reviewed(manifest, binaries[side]["sha256"])
                        if common is None:
                            common = current
                        if (common != current or manifest["source_sha256"] != digest
                                or manifest["mode"] != mode
                                or builds.setdefault(side, manifest["build_id"]) != manifest["build_id"]):
                            raise ValueError(f"measurement conditions changed in {directory}")
                        data[side] = operations(directory, manifest, width, tables)
                for group, pair in pairs(data["base"], data["candidate"], i):
                    if i:  # Verify both warmups, but exclude them from every statistic.
                        write_row(writer, (*group, *pair))
                        samples[group].append(pair[-1])
    with (out / "summary.csv").open("w", newline="") as f:
        writer = csv.writer(f)
        writer.writerow((*GROUP, "n", "na", "q1", "median", "q3", "iqr", "target", "guard"))
        for group, values in samples.items():
            if len(values) != 2 * meta["rounds"]:
                raise ValueError(f"wrong sample count for {group}")
            stats = summary(group[-1], values)
            if not eligible:
                stats = (*stats[:-2], None, None)
            write_row(writer, (*group, *stats))
    if not eligible:
        print("Screening only (partial suite or missing G05). Thresholds disabled.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for side in SIDES:
        parser.add_argument(side, type=Path, nargs="?")
    parser.add_argument("--out", type=Path, help="fresh output directory")
    parser.add_argument("--summarize", type=Path, metavar="DIR",
                        help="verify saved runs using their binaries, regenerate CSVs, "
                             "and compare to originals if --out is omitted")
    parser.add_argument("--control-cpu", type=int)
    parser.add_argument("--worker-cpus", metavar="CPU,CPU")
    parser.add_argument("--rounds", type=int, help="default 6 (12 pairs)")
    for name, choices in AXES.items():
        parser.add_argument("--" + name, nargs="+", choices=choices, type=type(choices[0]))
    args = parser.parse_args()
    start = time.monotonic()
    if args.summarize:
        if any(v is not None for k, v in vars(args).items() if k not in ("summarize", "out")):
            parser.error("--summarize takes its settings from metadata.json")
        root = args.summarize
        meta = json.loads((root / "metadata.json").read_text())
        if args.out:
            args.out.mkdir(parents=True)
            compare(root, args.out, meta)
        else:
            with TemporaryDirectory() as temp:
                compare(root, Path(temp), meta)
                for name in ("summary.csv", "paired.csv"):
                    if sha256(root / name) != sha256(Path(temp) / name):
                        raise ValueError(f"different {name}")
    else:
        if None in (args.base, args.candidate, args.out, args.control_cpu, args.worker_cpus):
            parser.error("specify base candidate --out DIR --control-cpu CPU --worker-cpus CPU,CPU")
        for name, default in dict(AXES, rounds=6).items():
            if getattr(args, name) is None:
                setattr(args, name, default)
        compare(args.out, args.out, prepare(args))
    print(f"{(args.out or args.summarize) / 'summary.csv'} finished in {time.monotonic() - start:.2f}s")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"comparison failed: {error}") from error
