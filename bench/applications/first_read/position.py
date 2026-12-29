"""Measure ordered and bound at independently varied read-function offsets."""
import argparse
from collections import defaultdict
import gzip
from itertools import product
import os
from pathlib import Path
from statistics import median
import subprocess
import time

from bench.stamp import runner
from ..records import decode, encode, file_hash, fixed, integer, require, seal, unseal
from . import series, tables


ARMS = ("ordered", "bound")
GRID = list(product(range(4), repeat=2))
# Each quartet uses each level once on each axis. Translating by (2, 2)
# reverses the order, so complementary shifts cancel linear order effects.
HALF = [(0, 0), (1, 2), (2, 1), (3, 3), (0, 1), (1, 3), (2, 0), (3, 2)]
ORDER = HALF + [((a+2) % 4, (b+2) % 4) for a, b in reversed(HALF)]
SHIFTS = [(a, b) for a, b in GRID if a != b]


def jobs():
    for block, (x, y) in enumerate([(0, 0), *SHIFTS]):
        for i, j in ORDER:
            a, b = (i+x) % 4, (j+y) % 4
            for arm in (ARMS if (block+a+b) % 2 == 0 else ARMS[::-1]):
                yield dict(block=block, mode="time" if block else "diag", arm=arm,
                           ordered_offset=a*16, bound_offset=b*16)


def check_stage():
    require("bound" in series.ARMS and len(series.ALL_CASES) == 27 and len(series.LOG_CASES) == 10,
            "prepare the bound series before measuring or replaying")


def report(samples):
    check_stage()
    times = defaultdict(dict)
    previous = 0
    for job, sample in zip(jobs(), samples, strict=True):
        require(set(sample) == {"job", "start", "end", "rows"} and encode(sample["job"]) == encode(job),
                "unexpected position result or order")
        start, end = sample["start"], sample["end"]
        require(integer(start) and integer(end) and previous <= start < end, "overlap")
        previous = end
        rows = sample["rows"]
        series.check(rows, job["arm"], job["mode"] == "time")
        if job["mode"] == "diag":
            continue
        require(sum(row["elapsed_ns"] for row in rows) <= end-start, "elapsed times outside process")
        for row in rows[-len(series.LOG_CASES):]:
            key = job["ordered_offset"], job["bound_offset"], row["case"], job["block"]
            times[key][job["arm"]] = row["elapsed_ns"], row["requests"]

    comparisons, blocks = [], []
    for (a, b), (name, *_) in product(GRID, series.LOG_CASES):
        fields = dict(ordered_offset=16*a, bound_offset=16*b, case=name)
        pairs = []
        for block in range(1, 13):
            (left, n), (right, m) = (times[16*a, 16*b, name, block][arm] for arm in ARMS)
            require(n == m, "different request counts")
            pairs.append(dict(**fields, block=block, ordered_ns=left/n, bound_ns=right/m, speed=left/right))
        blocks.extend(pairs)
        speeds = [pair["speed"] for pair in pairs]
        summary = dict(**fields, n=len(pairs), ordered_ns=median(p["ordered_ns"] for p in pairs),
                       bound_ns=median(p["bound_ns"] for p in pairs))
        tables._estimate(summary, "speed", speeds)
        summary["speed_wins"] = sum(v > 1 for v in speeds)
        comparisons.append(summary)

    contrasts = []
    offsets = (0, 16, 32, 48)
    for (name, *_), moved, measured, fixed_offset, offset in product(
            series.LOG_CASES, ARMS, ARMS, offsets, offsets[1:]):
        before, after = ((x, fixed_offset) if moved == "ordered" else (fixed_offset, x) for x in (0, offset))
        speeds = []
        for block in range(1, 13):
            left, n = times[*before, name, block][measured]
            right, m = times[*after, name, block][measured]
            require(n == m, "different request counts")
            speeds.append(left/right)
        row = dict(case=name, moved=moved, measured=measured, fixed_offset=fixed_offset, offset=offset, n=len(speeds))
        tables._estimate(row, "speed", speeds)
        row["speed_wins"] = sum(v > 1 for v in speeds)
        contrasts.append(row)
    return {"comparisons.csv": tables.csv_bytes(comparisons), "blocks.csv": tables.csv_bytes(blocks),
            "contrasts.csv": tables.csv_bytes(contrasts)}


def collect(root, output):
    check_stage()
    from . import position_link
    require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
    output.mkdir(parents=True)
    build = position_link.identity(root)
    # Keep checksum initialization out of the gap after the first timed child.
    for n, _, mask in series.CASES:
        series.checksum(n, mask, series.SIZES[n])
    before = series.environment()
    fixed(before)
    samples = []
    for job in jobs():
        a, b = job["ordered_offset"], job["bound_offset"]
        exe = position_link.binary(root, a, b)
        require(file_hash(exe) == position_link.expected_hash(build, a, b), "position binary changed")
        start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        child = subprocess.run(["taskset", "-c", str(series.WORKER), exe, job["mode"], job["arm"]],
                               capture_output=True, timeout=60, check=True, pass_fds=runner.PASS_FDS)
        end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        require(not child.stderr, f"unexpected stderr {child.stderr[:200]}")
        rows = [decode(line) for line in child.stdout.splitlines()]
        series.check(rows, job["arm"], job["mode"] == "time")
        samples.append(dict(job=job, start=start, end=end, rows=rows))
    after = series.environment()
    summary = series.machine_summary(before, after)
    series.check_machine(summary)
    require(encode(build) == encode(position_link.identity(root)), "release changed")
    runner.seal(output/"machine.gz", [before, after])
    data = seal(dict(build=build, samples=samples, environment=summary, machine_sha256=file_hash(output/"machine.gz")))
    reports = report(samples)
    runner.publish(output/"samples.json.gz", gzip.compress(runner.packed(data), mtime=0))
    for name, body in reports.items():
        runner.publish(output/name, body)


def verify(directory, root=None, series_dirs=()):
    check_stage()
    from . import position_link
    data = unseal(decode(gzip.decompress((directory/"samples.json.gz").read_bytes())))
    require(set(data) == {"build", "samples", "environment", "machine_sha256"}
            and series.sha256(data["machine_sha256"]), "invalid position metadata")
    position_link.check_build(data["build"])
    for path in series_dirs:
        record = unseal(decode(gzip.decompress((path/"samples.json.gz").read_bytes())))
        require(encode(record["build"]) == encode(data["build"]["release"]), f"wrong series release in {path}")
    series.check_machine(data["environment"])
    if root is not None:
        require(encode(data["build"]) == encode(position_link.identity(root)), "wrong release")
    machine = directory/"machine.gz"
    if root is not None or machine.exists():
        require(file_hash(machine) == data["machine_sha256"], "wrong machine record")
        require(series.machine_summary(*runner.read(machine)) == data["environment"], "wrong environment summary")
    for name, body in report(data["samples"]).items():
        require(body == (directory/name).read_bytes(), f"different {name}")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("operation", choices=("collect", "verify"))
    cli.add_argument("directory", type=Path)
    cli.add_argument("--release", type=Path)
    cli.add_argument("--series", type=Path, action="append", default=[],
                     help="compare a series record's build with the original release (repeatable)")
    args = cli.parse_args()
    root = args.release.resolve() if args.release else None
    if args.operation == "collect":
        require(root is not None, "missing release")
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            collect(root, args.directory)
    verify(args.directory, root, args.series)


if __name__ == "__main__":
    main()
