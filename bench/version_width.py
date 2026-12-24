"""Compare 32/64-bit versions from one binary. For DCTL and DCOTL this also
changes the writer ID width, so their ratios include both effects.
"""
import argparse
import csv
import hashlib
import json
from pathlib import Path
import subprocess
import sys


KEY = ("backend", "workload", "workers", "seed", "max_attempts", "mode")
SAME = ("input_hash", "program_hash", "generator_id", "requests", "run_order")
GLOBAL = "global-try"
WRITERS = {"dctl-bounded", "dcotl-bounded"}


def placement(environment):
    # The two launches sample frequencies independently.
    def clean(cpu):
        return {k: v for k, v in cpu.items() if k != "frequency_khz"}

    control = environment["control"]
    return dict(environment, control=clean(control) if control is not None else None,
                cpus=list(map(clean, environment["cpus"])))


def indexed(rows, width):
    result = {}
    for row in rows:
        key = tuple(row[k] for k in KEY)
        backend = row["backend"]
        applied = None if backend == GLOBAL else width
        measured = backend
        if applied is not None:
            if width == 64:
                measured += "-64"
            if row["mode"] == "diagnostic":
                measured += "-diagnostic"
        writer = width if backend in WRITERS else None
        if (key in result or row["schema_version"] != 8 or row["version_bits"] != width
                or row["backend_version_bits"] != applied or row["writer_id_bits"] != writer
                or row["measured_id"] != measured or row["status"] != "ok" or row["elapsed_ns"] <= 0):
            raise ValueError(f"duplicate or invalid {width}-bit result for {key}")
        result[key] = row
    return result


def pairs(left, right):
    if not left or left.keys() != right.keys():
        raise ValueError("missing peer")
    for key in sorted(left):
        a, b = left[key], right[key]
        if a["run_id"] == b["run_id"] or any(a[k] != b[k] for k in SAME):
            raise ValueError(f"different measurement conditions for {key}")
        if a["backend"] == GLOBAL:
            continue
        yield (*key, a["writer_id_bits"] or "NA", b["writer_id_bits"] or "NA", a["run_id"], b["run_id"], a["elapsed_ns"], b["elapsed_ns"],
               a["commits"], b["commits"], b["elapsed_ns"] / a["elapsed_ns"])


def verified(binary, digest, path, width):
    subprocess.run([binary, "verify", path], check=True, stdout=sys.stderr)
    manifest = json.loads((path / "manifest.json").read_text())
    config = manifest["config"]
    expected = width if WRITERS.intersection(config["backends"]) else None
    if (manifest["schema_version"] != 8 or config.pop("version_bits") != width
            or config.pop("writer_id_bits") != expected or not manifest["build"]["version64"]
            or not manifest["build"]["version32"]
            or manifest["build"]["binary_sha256"] != digest):
        raise ValueError(f"wrong executable or width in {path}")
    with (path / "runs.jsonl").open() as rows:
        data = indexed(map(json.loads, rows), width)
    # A verified resume can inherit some rows from an earlier journal.
    # Only compare complete local suites to avoid silently losing peers.
    scheduled = manifest["schedule"]["rows"]
    if len(data) != len(scheduled) or {r["run_id"] for r in data.values()} != set(scheduled):
        raise ValueError(f"expected every scheduled row in the local journal of {path}")
    return (config, placement(manifest["environment"]), manifest["build_id"]), data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "narrow", "wide"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with binary.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    conditions, left = verified(binary, digest, args.narrow, 32)
    other, right = verified(binary, digest, args.wide, 64)
    if conditions != other:
        raise ValueError("configuration, placement or build differs")
    rows = list(pairs(left, right))
    if not rows:
        raise ValueError("no versioned backend")
    writer = csv.writer(sys.stdout)
    writer.writerow((*KEY, "writer_id_bits32", "writer_id_bits64", "run32", "run64",
                     "ns32", "ns64", "commits32", "commits64", "ns64_over_ns32"))
    writer.writerows(rows)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"width comparison failed: {error}") from error
