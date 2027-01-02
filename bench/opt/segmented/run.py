#!/usr/bin/env python3
"""Run or reaggregate the OPT1 two-segment comparison on Linux."""

import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tomllib
from collections import defaultdict
from fractions import Fraction

HERE = Path(__file__).resolve().parent
SIDES = ("baseline", "candidate")
BACKENDS = ("global-try", "tl2-bounded", "tl2-bounded-64", "norec-bounded", "norec-bounded-64")
PHASES = ("reserve", "prepare", "publish", "resubmit", "trim", "reclaim")
ROUNDS = 12
SAMPLES = 128


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def build(root, project):
    crates = {"stm": [], "stm-spi": [], "stm-host": [], "stm-workloads": ["free-list"],
              "stm-backends": ["global-try", "tl2-bounded", "norec-bounded", "version64"]}
    project.mkdir()
    manifest = """[workspace]
[package]
name = "segmented-comparison"
version = "0.0.0"
edition = "2024"

[features]
named-fields = []

[dependencies]
rustix = { version = "1", features = ["thread"] }
serde_json = "1"
"""
    sources = [root / "Cargo.toml", root / "Cargo.lock"]
    for crate, features in crates.items():
        path = root / "crates" / crate
        package = tomllib.loads((path / "Cargo.toml").read_text())["package"]["name"]
        manifest += (f'{crate} = {{ package = "{package}", path = {json.dumps(str(path))}, '
                     f'features = {json.dumps(features)} }}\n')
    # Older comparison trees keep segmented storage in stm-host.
    storage = [name for name in ("stm-alloc", "effect-stm-sync") if (root / "crates" / name).is_dir()]
    for crate in [*crates, "stm-ir", "stm-compiler", "stm-macros", *storage]:
        path = root / "crates" / crate
        sources += [path / "Cargo.toml", *sorted((path / "src").rglob("*.rs"))]
    digest = hashlib.sha256()
    for path in sources:
        digest.update(f"{path.relative_to(root)} {sha256(path)}\n".encode())
    (project / "Cargo.toml").write_text(manifest)
    (project / "src").mkdir()
    shutil.copyfile(HERE / "main.rs", project / "src/main.rs")
    shutil.copyfile(root / "Cargo.lock", project / "Cargo.lock")
    # Cargo prunes unrelated workspace entries and adds the local driver.
    command = ["cargo", "+stable", "build", "--release", "--offline", "--target-dir", "target"]
    if "NodeRef(" in (root / "crates/stm-ir/src/lib.rs").read_text():
        command += ["--features", "named-fields"]
    subprocess.run(command, cwd=project, check=True)
    shutil.copy(project / "target/release/segmented-comparison", project / "driver")
    return {"root": str(root), "sources_sha256": digest.hexdigest(),
            "binary_sha256": sha256(project / "driver"), "lock_sha256": sha256(project / "Cargo.lock")}


def require(valid, label):
    if not valid:
        raise ValueError(f"invalid {label}")


def quantile(ordered, percent):
    if not ordered:
        return None
    i, fraction = divmod((len(ordered) - 1) * percent, 100)
    if fraction == 0:
        return Fraction(ordered[i])
    return ordered[i] + (ordered[i + 1] - ordered[i]) * Fraction(fraction, 100)


def check_times(values, count):
    require(isinstance(values, list) and len(values) == count
            and all(type(x) is int and x >= 0 for x in values), "latency samples")


def metrics(row, workers, requests, limit, timed):
    require(row["timed"] is timed and len(row["workers"]) == workers
            and type(row["elapsed_ns"]) is int and row["elapsed_ns"] > 0, "run mode or elapsed")
    per_worker = requests // workers
    committed = 0
    success, failed = [], []
    for w in row["workers"]:
        ok, attempts, conflicts = w["ok"], w["attempts"], w["conflicts"]
        require(all(type(x) is int for x in (ok, attempts, conflicts))
                and 0 <= ok <= per_worker and attempts == ok + conflicts
                and ok + (per_worker - ok) * limit <= attempts <= per_worker * limit,
                "worker counters")
        require(workers != 1 or (ok == per_worker and conflicts == 0), "single-worker conflict")
        check_times(w["success_ns"], ok if timed else 0)
        check_times(w["limit_ns"], per_worker - ok if timed else 0)
        require(sum(w["success_ns"]) + sum(w["limit_ns"]) <= row["elapsed_ns"],
                "worker latency exceeding elapsed time")
        success.extend(w["success_ns"])
        failed.extend(w["limit_ns"])
        committed += ok
    if timed:
        return {"latency_success_rate": Fraction(committed, requests),
                "success_p99_ns": quantile(sorted(success), 99),
                "limit_p99_ns": quantile(sorted(failed), 99),
                "all_p99_ns": quantile(sorted(success + failed), 99)}
    return {"throughput": Fraction(committed * 10**9, row["elapsed_ns"]),
            "success_rate": Fraction(committed, requests)}


def validate(path, seed, meta):
    with path.open() as stream:
        try:
            return validate_rows(map(json.loads, stream), seed, meta)
        except StopIteration as error:
            raise ValueError("truncated batch") from error


def validate_rows(rows, seed, meta, samples=None):
    if samples is None:
        samples = SAMPLES
    requests = meta["requests"]
    require(next(rows) == {"seed": seed, "cpus": meta["cpus"], "requests": requests,
                        "control_cpu": meta["control_cpu"], "programs": meta["programs"]}, "batch inputs or program hashes")
    result = {}
    for backend in BACKENDS:
        for limit in (1, 8):
            for workers in (1, 2):
                for operation in ("sum", "replace_pair"):
                    key = backend, operation, workers, limit
                    result[key] = {}
                    for timed in (False, True):
                        row = next(rows)
                        require((row["backend"], row["operation"], row["limit"]) ==
                                (backend, operation, limit), "normal condition")
                        result[key].update(metrics(row, workers, requests, limit, timed))
            row = next(rows)
            require((row["backend"], row["limit"]) == (backend, limit), "management condition")
            for phase in PHASES:
                times = row[phase]
                count = 0 if phase == "reclaim" and backend == "global-try" else samples
                check_times(times, count)
                if count:
                    times.sort()
                    result[backend, phase, 1, limit] = {
                        "p50_ns": quantile(times, 50), "p99_ns": quantile(times, 99)}
    end = object()
    require(next(rows, end) is end, "extra rows")
    return result


def change(series, a, b):
    if a is None or b is None:
        return None
    if series == "ratio":
        return Fraction(b, a) if a else None
    return Fraction(b) - a


def schedule():
    for seed in range(1, ROUNDS + 1):
        for side in SIDES if seed % 2 else reversed(SIDES):
            yield seed, side


def parameters(requests, cpus, control):
    require(type(requests) is int and 2 <= requests <= 1_000_000 and requests % 2 == 0,
            "requests (expected an even number from 2 to 1000000)")
    require(len(cpus) == len(set(cpus)) == 2 and all(type(x) is int and x >= 0 for x in cpus),
            "CPUs (expected two distinct IDs)")
    require(type(control) is int and control >= 0 and control not in cpus, "control CPU")


def summarize(out):
    meta = json.loads((out / "metadata.json").read_text())
    parameters(meta["requests"], meta["cpus"], meta["control_cpu"])
    require(meta["management_cpu"] == meta["cpus"][0], "management CPU")
    require(len(meta["runs"]) == ROUNDS * 2, "round count")
    grouped = defaultdict(list)
    pair = {}
    for run, (seed, side) in zip(meta["runs"], schedule(), strict=True):
        path = out / f"{seed:02}-{side}.jsonl"
        require((run["seed"], run["side"], run["sha256"]) == (seed, side, sha256(path)),
                f"order or digest for {path}")
        pair[side] = validate(path, seed, meta)
        if len(pair) == 2:
            for key, metrics_a in pair["baseline"].items():
                for metric, a in metrics_a.items():
                    b = pair["candidate"][key][metric]
                    grouped[*key, metric, "baseline"].append(a)
                    grouped[*key, metric, "candidate"].append(b)
                    if metric != "throughput":
                        grouped[*key, metric, "difference"].append(change("difference", a, b))
                    if metric not in ("success_rate", "latency_success_rate"):
                        grouped[*key, metric, "ratio"].append(change("ratio", a, b))
            pair.clear()
    with (out / "summary.csv").open("w", newline="") as f:
        writer = csv.writer(f)
        writer.writerow(["backend", "operation", "workers", "max_attempts", "metric",
                         "series", "n", "missing", "q25", "median", "q75", "median_exact"])
        for key, values in sorted(grouped.items()):
            valid = sorted(x for x in values if x is not None)
            quartiles = [quantile(valid, q) for q in (25, 50, 75)]
            display = ["NA" if value is None else float(value) for value in quartiles]
            writer.writerow([*key, len(valid), ROUNDS - len(valid), *display,
                             quartiles[1] if valid else "NA"])


def compare(args):
    cpus = ([int(x) for x in args.cpus.split(",")] if args.cpus
            else sorted(os.sched_getaffinity(0) - {args.control_cpu})[:2])
    parameters(args.requests, cpus, args.control_cpu)
    require(set(cpus) | {args.control_cpu} <= os.sched_getaffinity(0), "CPU placement")
    out = args.out.resolve()
    out.mkdir(parents=True)
    builds = {side: build(getattr(args, side).resolve(), out / side) for side in SIDES}
    meta = {"requests": args.requests, "cpus": cpus, "platform": platform.platform(),
            "control_cpu": args.control_cpu, "management_cpu": cpus[0],
            "rustc": subprocess.check_output(["rustc", "+stable", "-vV"], text=True),
            "rustflags": os.environ.get("RUSTFLAGS"), "builds": builds, "runs": [],
            "driver_sha256": sha256(HERE / "main.rs"), "wrapper_sha256": sha256(HERE / "run.py")}
    for seed, side in [(0, name) for name in SIDES] + list(schedule()):
        path = out / f"{seed:02}-{side}.jsonl"
        require(sha256(out / side / "driver") == builds[side]["binary_sha256"], "binary digest")
        with path.open("xb") as f:
            subprocess.run([out / side / "driver", *map(str, (seed, args.requests, args.control_cpu, *cpus))],
                           stdout=f, check=True, timeout=120)
        if seed == 0:
            with path.open() as f:
                meta.setdefault("programs", json.loads(f.readline())["programs"])
            validate(path, seed, meta)
        else:
            meta["runs"].append({"seed": seed, "side": side, "sha256": sha256(path)})
    (out / "metadata.json").write_text(json.dumps(meta, indent=2) + "\n")
    summarize(out)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    trial = commands.add_parser("compare")
    trial.add_argument("--baseline", type=Path, required=True)
    trial.add_argument("--candidate", type=Path, required=True)
    trial.add_argument("--out", type=Path, required=True)
    trial.add_argument("--cpus", help="two allowed Linux CPU IDs, e.g. 2,4")
    trial.add_argument("--control-cpu", type=int, default=4)
    trial.add_argument("--requests", type=int, default=4096)
    commands.add_parser("summarize").add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "compare":
        compare(args)
    else:
        summarize(args.out)
