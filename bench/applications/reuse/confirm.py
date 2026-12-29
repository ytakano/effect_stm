"""Fresh paired synthetic timings from the three published phase builds."""

import argparse
import csv
import fcntl
from hashlib import sha256
from importlib import import_module
from io import StringIO
import json
import os
from pathlib import Path
from statistics import median
import sys
from types import ModuleType

HERE = Path(__file__).resolve().parent
REFERENCE = HERE / "data/phase"
LOCK = HERE.parents[2] / "results/applications/.measurement.lock"
LAYOUTS = ("normal", "layout17", "layout43")
VARIANTS = ("ordered", "always", "phase", "matched", "plain", "control")
CASES = (*(f"{name}-{n}" for name in ("unique", "cycle") for n in (8, 15, 16, 64)),
         "wide-unique-8", "wide-cycle-8", "tail-16", "tail-17", "tail-64", "few-64",
         "exact-64", "pending-64", "ascending-64", "duplicate-64")
COLUMNS = ("layout", "block", "order", "variant", *CASES)
SUMMARY = ("layout", "case", "variant", "speed", "wins", "phase_speed", "phase_wins")
CYCLES = 5


def encode(obj):
    return (json.dumps(obj, indent=2, allow_nan=False) + "\n").encode()


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def references(directory=REFERENCE):
    records = {}
    for layout, seed in zip(LAYOUTS, (None, 17, 43), strict=True):
        path = directory / layout / "provenance.json"
        row = json.loads(path.read_bytes())
        checksum = row.pop("checksum")
        if (sha256(encode(row)).hexdigest() != checksum or row["build"]["seed"] != seed
                or sha256(encode(row["build"])).hexdigest() != row["build_sha256"]
                or tuple(row["build"]["features"]) != VARIANTS[:-1]):
            raise ValueError(f"invalid phase provenance: {layout}")
        records[layout] = row
    return records


def orders():
    # Independent schedule for offline verification without the patched tree.
    sequence = [tuple(VARIANTS[(i + k) % 6] for i in (0, 1, 5, 2, 4, 3)) for k in range(6)]
    return sequence + [order[::-1] for order in sequence]


def schedule(sequence):
    for block, order in enumerate(sequence * CYCLES):
        start = block % len(LAYOUTS)
        for layout in LAYOUTS[start:] + LAYOUTS[:start]:
            for position, variant in enumerate(order):
                yield layout, block, position, variant


def driver(phase, refs):
    apps = phase.resolve() / "bench/applications"
    reference = refs["normal"]
    if (digest(apps / "reuse/measure.py") != reference["driver"]
            or digest(apps / "reuse/probe.py") != reference["build"]["sources"]["script"]):
        raise ValueError("expected the phase experiment source")
    # Give the isolated tree its own package even when the base drivers are imported.
    package = ModuleType("_phase_applications")
    package.__path__ = [str(apps)]
    sys.modules[package.__name__] = package
    return import_module("_phase_applications.reuse.measure")


def validate(measure, builds, refs):
    if (measure.orders() != orders() or tuple(measure.probe.CASES) != CASES
            or measure.VARIANTS != VARIANTS):
        raise ValueError("different phase schedule")
    for layout, ref in refs.items():
        build = builds[layout]
        if (digest(Path(measure.__file__)) != ref["driver"]
                or measure.probe.sources() != ref["build"]["sources"]
                or digest(build / "build.json") != ref["build_sha256"]
                or measure.probe.hashes(build) != ref["build"]["binaries"]):
            raise ValueError(f"changed phase source or build: {layout}")


def render(header, rows):
    output = StringIO()
    writer = csv.writer(output, lineterminator="\n")
    writer.writerow(header)
    writer.writerows(rows)
    return output.getvalue().encode()


def summarize(raw):
    rows = csv.reader(StringIO(raw.decode()))
    if next(rows, []) != list(COLUMNS):
        raise ValueError("unexpected timing columns")
    times = {}
    for expected, row in zip(schedule(orders()), rows, strict=True):
        if (len(row) != len(COLUMNS) or row[:4] != list(map(str, expected))
                or any(not s.isascii() or not s.isdecimal() or s.startswith("0") for s in row[4:])):
            raise ValueError(f"invalid timing row for {expected}")
        layout, block, _, variant = expected
        times[layout, block, variant] = tuple(map(int, row[4:]))
    for layout in LAYOUTS:
        for i, case in enumerate(CASES):
            for variant in VARIANTS:
                summary = [layout, case, variant]
                for base in ("ordered", "phase"):
                    ratios = [times[layout, b, base][i] / times[layout, b, variant][i]
                              for b in range(len(orders()) * CYCLES)]
                    summary.extend((median(ratios), sum(r > 1 for r in ratios)))
                yield summary


def provenance(raw, summary, refs):
    return encode(dict(cpu=6, cycles=CYCLES, driver=digest(Path(__file__)),
                       phase={k: v["build_sha256"] for k, v in refs.items()},
                       tables={"blocks.csv": sha256(raw).hexdigest(),
                               "medians.csv": sha256(summary).hexdigest()}))


def check(output, reference=REFERENCE):
    raw = (output / "blocks.csv").read_bytes()
    summary = render(SUMMARY, summarize(raw))
    if ((output / "medians.csv").read_bytes() != summary
            or (output / "provenance.json").read_bytes() != provenance(raw, summary, references(reference))):
        raise ValueError("changed timings, medians or provenance")


def pin_check():
    if os.sched_getaffinity(0) != {6}:
        raise ValueError("pin to CPU 6 with taskset")


def run(phase, directories, output, reference=REFERENCE):
    pin_check()
    builds = dict(zip(LAYOUTS, directories, strict=True))
    LOCK.parent.mkdir(parents=True, exist_ok=True)
    with LOCK.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        refs = references(reference)
        measure = driver(phase, refs)
        validate(measure, builds, refs)
        before = digest(Path(__file__))
        output.mkdir(parents=True)
        samples = []
        for layout, block, position, variant in schedule(measure.orders()):
            pin_check()
            binary = "ordered" if variant == "control" else variant
            rows = measure.probe.synthetic(builds[layout], binary, False)
            samples.append((layout, block, position, variant, *(r["elapsed_ns"] for r in rows)))
        pin_check()
        validate(measure, builds, refs)
        if before != digest(Path(__file__)):
            raise ValueError("confirmation driver changed")
    raw = render(COLUMNS, samples)
    summary = render(SUMMARY, summarize(raw))
    (output / "blocks.csv").write_bytes(raw)
    (output / "medians.csv").write_bytes(summary)
    (output / "provenance.json").write_bytes(provenance(raw, summary, refs))
    check(output, reference)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    live = commands.add_parser("run")
    live.add_argument("builds", nargs=3, type=Path)
    live.add_argument("output", type=Path)
    live.add_argument("--phase", type=Path, default=Path.cwd())
    offline = commands.add_parser("check")
    offline.add_argument("output", type=Path)
    for command in (live, offline):
        command.add_argument("--reference", type=Path, default=REFERENCE,
                             help="phase results with normal, layout17 and layout43 subdirectories")
    args = parser.parse_args()
    if args.command == "run":
        run(args.phase, args.builds, args.output, args.reference)
    else:
        check(args.output, args.reference)
