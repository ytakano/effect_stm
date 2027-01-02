#!/usr/bin/env python3
"""Compare identical FreeList requests using two external Cargo projects."""

import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import time
import tomllib
from collections import defaultdict

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
BASE_COMMIT = "c1631db14aba3d3c3727255b00350cf8f249b211"
BASE_SHA256 = "601706605c46687c150f8ac93b8c5620ee81bf2c1566be6f9fc319eaa6cd2f11"
BASE = ROOT / "results/goal-d1-wm2-20261220/I11/baseline"
FIELDS = ("backend phase workers status response_ns manager_attempts manager_conflicts "
          "pending_bytes extra_ns reclaim_polls traffic_capped read_ok read_failed "
          "read_attempts read_conflicts read_limit manager_limit reclaim_limit "
          "traffic_limit hold_us").split()
CRATES = ["stm", "stm-host", "stm-spi", "stm-backends"]
BACKENDS = ["global-try", "tl2-bounded", "norec-bounded"]


def build(root, project, version, source):
    project.mkdir(parents=True, exist_ok=True)
    dependencies = []
    for crate in CRATES:
        path = root / "crates" / crate
        package = tomllib.loads((path / "Cargo.toml").read_text())["package"]["name"]
        features = {"stm": ["macros", "free-list"], "stm-backends": BACKENDS}.get(crate, [])
        dependencies.append(f'{crate} = {{ package = "{package}", path = {json.dumps(str(path))}, '
                            f'features = {json.dumps(features)} }}')
    manifest = f"""[workspace]

[package]
name = "snapshot-comparison"
version = "0.0.0"
edition = "2024"

[[bin]]
name = "snapshot-comparison"
path = {json.dumps(str(source))}

[features]
snapshot = []
named-fields = []

[dependencies]
""" + "\n".join(dependencies) + "\n"
    previous = project / "Cargo.toml"
    if previous.exists() and 'name = "snapshot-comparison"' not in previous.read_text():
        raise ValueError(f"refusing to replace unrelated project: {project}")
    previous.write_text(manifest)
    shutil.copyfile(root / "Cargo.lock", project / "Cargo.lock")
    command = ["cargo", "+stable", "build", "--release", "--offline",
               "--target-dir", str(project / "target")]
    if version == "snapshot":
        command += ["--features", "snapshot"]
    if "NodeRef(" in (root / "crates/stm-ir/src/lib.rs").read_text():
        command += ["--features", "named-fields"]
    subprocess.run(command, cwd=project, check=True)
    return project / "target/release/snapshot-comparison"


def fingerprint(root):
    digest = hashlib.sha256()
    paths = [root / "Cargo.toml", root / "Cargo.lock"]
    # Older comparison trees keep segmented storage in stm-host.
    storage = [name for name in ("stm-alloc", "effect-stm-sync") if (root / "crates" / name).is_dir()]
    for crate in CRATES + ["stm-macros", "stm-compiler", "stm-ir", *storage]:
        path = root / "crates" / crate
        paths += [path / "Cargo.toml", *sorted((path / "src").rglob("*.rs"))]
    for path in paths:
        digest.update(str(path.relative_to(root)).encode() + b"\0" + path.read_bytes() + b"\0")
    return digest.hexdigest()


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify_inputs(metadata, source, binaries):
    for name, digest in metadata["harness"].items():
        if sha256(HERE / name) != digest:
            raise RuntimeError(f"driver changed: {name}")
    if sha256(source) != metadata["harness"]["main.rs"]:
        raise RuntimeError("staged main.rs changed")
    for version, binary in binaries.items():
        if sha256(binary) != metadata["trees"][version]["binary_sha256"]:
            raise RuntimeError(f"binary changed: {binary}")


def validate(rows, parameters):
    rounds, samples, requests = (parameters[k] for k in ("rounds", "samples", "requests"))
    if min(rounds, samples, requests) < 1 or requests % 8:
        raise ValueError("invalid measurement parameters")
    if len(rows) != 2 * rounds * len(BACKENDS) * (5 + 2 * samples):
        raise ValueError("unexpected sample count")
    # main.rs emits the same ordered conditions in every round of each build.
    conditions = [("normal", str(w)) for w in (1, 2, 4, 8)]
    conditions += [("publish", "2"), ("trim", "2")] * samples + [("held_trim", "1")]
    expected = [(b, *condition) for b in BACKENDS for condition in conditions]
    seen = set()
    for row in rows:
        if list(row) != ["version", "round", "index", *FIELDS, "ok_per_second"] or None in row.values():
            raise ValueError("invalid raw.csv fields")
        key = version, repeat, index = row["version"], int(row["round"]), int(row["index"])
        if (version not in ("rwlock", "snapshot") or not 1 <= repeat <= rounds
                or not 0 <= index < len(expected) or key in seen):
            raise ValueError(f"duplicate or invalid sample key: {key}")
        seen.add(key)
        phase, status = row["phase"], row["status"]
        if (row["backend"], phase, row["workers"]) != expected[index]:
            raise ValueError(f"wrong condition: {key}")
        n = {k: int(row[k]) for k in FIELDS[4:] if k != "extra_ns"}
        elapsed, ok, failed = n["response_ns"], n["read_ok"], n["read_failed"]
        if (min(n.values()) < 0 or elapsed == 0 or n["traffic_capped"] > 1
                or n["read_attempts"] != ok + n["read_conflicts"]
                or not failed * n["read_limit"] + ok <= n["read_attempts"] <= (ok + failed) * n["read_limit"]):
            raise ValueError(f"invalid timing or read counters: {key}")
        if phase == "normal":
            if (ok + failed != requests or float(row["ok_per_second"]) != ok * 1e9 / elapsed
                    or status != "ok" or n["manager_attempts"] or n["manager_conflicts"]):
                raise ValueError(f"invalid normal trial: {key}")
        elif (row["ok_per_second"] or status not in ("ok", "retry_limit", "reclaim_limit")
              or not 1 <= n["manager_attempts"] <= n["manager_limit"]
              or n["manager_attempts"] != n["manager_conflicts"] + (status != "retry_limit")
              or (status == "retry_limit" and n["manager_attempts"] != n["manager_limit"])):
            raise ValueError(f"invalid management trial: {key}")
        extra, pending, polls = row["extra_ns"], n["pending_bytes"], n["reclaim_polls"]
        removed = phase in ("trim", "held_trim") and status != "retry_limit"
        if (pending and (version != "snapshot" or not removed or not 1 <= polls <= n["reclaim_limit"])
                or not pending and (polls or status == "reclaim_limit")
                or status == "reclaim_limit" and polls != n["reclaim_limit"]
                or (extra != "") != (removed and status == "ok")
                or extra and (int(extra) < 0 or not pending and int(extra) != 0)):
            raise ValueError(f"invalid reclamation timing: {key}")


def collect(binary, requests, samples, timeout):
    raw = subprocess.run([binary, str(requests), str(samples)], timeout=timeout,
                         check=True, text=True, stdout=subprocess.PIPE).stdout
    rows = list(csv.DictReader(raw.splitlines(), fieldnames=FIELDS))
    if len(rows) != 3 * (5 + 2 * samples):
        raise ValueError(f"incomplete batch: {len(rows)} rows")
    for row in rows:
        if None in row or None in row.values():
            raise ValueError(f"invalid sample {row!r}")
        if row["phase"] == "normal":
            row["ok_per_second"] = int(row["read_ok"]) * 1e9 / int(row["response_ns"])
        else:
            row["ok_per_second"] = ""
    return rows


def distribution(summary, name, values):
    ordered = sorted(values)
    summary[f"{name}_median"] = statistics.median(ordered) if ordered else ""
    summary[f"{name}_p95"] = ordered[(95 * len(ordered) - 1) // 100] if ordered else ""


def summarize(rows):
    groups = defaultdict(list)
    for row in rows:
        key = (row["version"], row["backend"], row["phase"], row["workers"])
        groups[key].append(row)
    for (version, backend, phase, workers), group in sorted(groups.items()):
        # A capped reader may have stopped before the manager arrived.
        valid = [r for r in group if not int(r["traffic_capped"])]
        summary = dict(version=version, backend=backend, phase=phase, workers=workers,
                       samples=len(group), traffic_capped=len(group)-len(valid))
        for status in ["ok", "retry_limit", "reclaim_limit"]:
            summary[status] = sum(r["status"] == status for r in valid)
        for field in ["read_ok", "read_failed", "read_attempts", "read_conflicts",
                      "manager_attempts", "manager_conflicts"]:
            summary[field] = sum(int(r[field]) for r in valid)
        summary["pending_count"] = sum(int(r["pending_bytes"]) > 0 for r in valid)
        summary["max_pending_bytes"] = max((int(r["pending_bytes"]) for r in valid), default="")
        for field in ["response_ns", "manager_attempts", "manager_conflicts", "pending_bytes",
                      "extra_ns", "reclaim_polls", "read_conflicts", "ok_per_second"]:
            distribution(summary, field, (float(r[field]) for r in valid if r[field] != ""))
        distribution(summary, "success_ns", (int(r["response_ns"]) for r in valid
                                             if r["status"] != "retry_limit"))
        distribution(summary, "failure_ns", (int(r["response_ns"]) for r in valid
                                             if r["status"] == "retry_limit"))
        distribution(summary, "deferred_extra_ns", (int(r["extra_ns"]) for r in valid
                                                    if int(r["pending_bytes"]) and r["extra_ns"]))
        distribution(summary, "return_ns", (int(r["response_ns"]) + int(r["extra_ns"])
                                            for r in valid if r["extra_ns"] != ""))
        yield summary


def write_rows(path, rows):
    with path.open("x", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=list(rows[0]))
        writer.writeheader()
        writer.writerows(rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", type=Path, default=BASE)
    parser.add_argument("--head", type=Path, default=ROOT)
    parser.add_argument("--build-dir", type=Path, default=ROOT / "target/snapshot-comparison")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--rounds", type=int, default=11)
    parser.add_argument("--requests", type=int, default=80000)
    parser.add_argument("--samples", type=int, default=12)
    parser.add_argument("--timeout", type=int, default=30)
    parser.add_argument("--summarize", type=Path, help="recreate the summary from raw.csv on stdout")
    args = parser.parse_args()
    if args.summarize:
        import sys
        metadata = json.loads(args.summarize.with_name("metadata.json").read_text())
        if metadata["status"] != "complete":
            parser.error("measurement did not complete")
        with args.summarize.open() as stream:
            raw = list(csv.DictReader(stream))
        validate(raw, metadata["parameters"])
        rows = list(summarize(raw))
        writer = csv.DictWriter(sys.stdout, fieldnames=list(rows[0]))
        writer.writeheader()
        writer.writerows(rows)
        return
    if min(args.requests, args.rounds, args.samples, args.timeout) < 1 or args.requests % 8:
        parser.error("positive limits required; requests must be a multiple of 8")
    trees = {"rwlock": args.base.resolve(), "snapshot": args.head.resolve()}
    if trees["rwlock"] == trees["snapshot"]:
        parser.error("supply two separate trees")
    if fingerprint(trees["rwlock"]) != BASE_SHA256:
        parser.error(f"baseline inputs do not match {BASE_COMMIT}")
    output = args.out or ROOT / "results" / time.strftime("snapshot-%Y%m%d-%H%M%S")
    output.mkdir(parents=True, exist_ok=False)
    stamp = output / "metadata.json"
    # Both Cargo projects compile this single frozen input.
    source = output.resolve() / "main.rs"
    source.write_bytes((HERE / "main.rs").read_bytes())
    metadata = {
        "status": "building",
        "base_commit": BASE_COMMIT,
        "parameters": vars(args),
        "trees": {v: {"root": str(t), "sha256": fingerprint(t)} for v, t in trees.items()},
        "harness": {"main.rs": sha256(source), "run.py": sha256(HERE / "run.py")},
        "platform": platform.platform(),
        "affinity": sorted(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else None,
        "rustc": subprocess.check_output(["rustc", "+stable", "-vV"], text=True),
        "environment": {k: os.getenv(k) for k in ["RUSTFLAGS", "CARGO_BUILD_JOBS", "RUSTUP_TOOLCHAIN"]},
        "order": [],
    }
    stamp.write_text(json.dumps(metadata, default=str, indent=2) + "\n")
    projects = {v: args.build_dir.resolve() / v for v in trees}
    binaries = {}
    for v, t in trees.items():
        verify_inputs(metadata, source, binaries)
        binaries[v] = build(t, projects[v], v, source)
        metadata["trees"][v]["binary_sha256"] = sha256(binaries[v])
    verify_inputs(metadata, source, binaries)
    for v, binary in binaries.items():
        shutil.copyfile(projects[v] / "Cargo.lock", output / f"{v}.lock")
        collect(binary, min(8000, args.requests), 1, args.timeout)
    metadata["status"] = "measuring"
    stamp.write_text(json.dumps(metadata, default=str, indent=2) + "\n")
    rows = []
    for repeat in range(args.rounds):
        for version in list(trees)[::(-1 if repeat % 2 else 1)]:
            metadata["order"].append(version)
            batch = collect(binaries[version], args.requests, args.samples, args.timeout)
            rows.extend(dict(version=version, round=repeat+1, index=i, **row)
                        for i, row in enumerate(batch))
    validate(rows, metadata["parameters"])
    write_rows(output / "raw.csv", rows)
    write_rows(output / "summary.csv", list(summarize(rows)))
    for v, t in trees.items():
        if metadata["trees"][v]["sha256"] != fingerprint(t):
            raise RuntimeError(f"source tree changed during measurement: {t}")
    verify_inputs(metadata, source, binaries)
    metadata["status"] = "complete"
    stamp.write_text(json.dumps(metadata, default=str, indent=2) + "\n")
    print(output)


if __name__ == "__main__":
    main()
