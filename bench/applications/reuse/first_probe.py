"""Isolate the extra empty-log branch against the published phase probes."""
import argparse
from collections import defaultdict
from contextlib import contextmanager
import csv
import fcntl
from hashlib import sha256
import json
from pathlib import Path
import re
from statistics import median

if __package__:
    from . import confirm, measure
else:
    import confirm
    import measure

SEEDS = dict(zip(confirm.LAYOUTS, (None, 17, 43), strict=True))
BINARY = dict(ordered="ordered", matched="matched", first="matched", control="ordered")
FEATURES = dict(matched="ss-reuse-match")
BACKEND = "5f1532df30edf0017a0a0e9362ba9517cbc3deaabcac59fce7086d7e96bd74d9"
LABELS = ("layout", "case", "mapping", "variant")
DIAG = ("layout", *measure.TABLES["diagnostics.csv"])
TIME = (*LABELS, "block", "order", "rounds", "checksum", "elapsed_ns", "speed", "matched_speed")
SUMMARY = (*LABELS, "speed", "wins", "matched_speed", "matched_wins")
digest, unique = measure.probe.digest, measure.probe.unique


@contextmanager
def first_only(probe):
    original = probe.FEATURES
    try:
        probe.FEATURES = FEATURES
        yield
    finally:
        probe.FEATURES = original


def source_info(source, refs):
    probe = confirm.driver(source, refs).probe
    old = refs["normal"]["build"]
    if (digest(source / "crates/stm-backends/src/ss_stm.rs") != BACKEND
            or probe.sources() != old["sources"] or probe.FEATURES != old["features"]
            or digest(source / "crates/stm-backends/src/lib.rs") != old["lib"]
            or digest(source / "Cargo.lock") != old["lock"]):
        raise ValueError("wrong first source")
    return probe


def validate(layout, info, refs):
    old = refs[layout]["build"]
    phase = {h for ref in refs.values() for h in ref["build"]["binaries"].values()}
    binaries = info["binaries"]
    if (info != dict(old, features=FEATURES, backend=BACKEND, binaries=binaries)
            or BACKEND == old["backend"] or not phase.isdisjoint(binaries.values())
            or info["seed"] != SEEDS[layout] or set(binaries) != {"probe-matched", "replay-matched"}
            or any(not re.fullmatch("[0-9a-f]{64}", h) for h in binaries.values())):
        raise ValueError(f"{layout}: foreign first build")


def build(source, output, refs, layout=None):
    probe = source_info(source, refs)
    with first_only(probe):
        for name in [layout] if layout else SEEDS:
            folder = output / name
            probe.build(source, folder, SEEDS[name])
            info = json.loads((folder / "build.json").read_bytes(), object_pairs_hook=unique)
            validate(name, info, refs)
    source_info(source, refs)


def preflight(source, first, old, inputs, refs):
    probe = source_info(source, refs)
    builds = {}
    for layout in SEEDS:
        ref = refs[layout]
        baseline = probe.preflight(old[layout], inputs)
        if any(ref[k] != v for k, v in baseline.items()):
            raise ValueError(f"{layout}: changed phase build or inputs")
        with first_only(probe):
            saved = probe.preflight(first / layout, inputs)
        validate(layout, saved["build"], refs)
        if saved["build_sha256"] != sha256(confirm.encode(saved["build"])).hexdigest():
            raise ValueError("changed first manifest")
        builds[layout] = saved["build"]
    return probe, builds


def templates(reference, refs):
    """Require identical non-timing output across the published runs and the new ones."""
    expected = {}
    for layout, ref in refs.items():
        for diag, name in ((True, "diagnostics.csv"), (False, "blocks.csv")):
            path = reference / layout / name
            if digest(path) != ref["tables"][name]:
                raise ValueError("changed phase tables")
            with path.open() as stream:
                for row in csv.DictReader(stream):
                    if row["variant"] not in BINARY.values():
                        continue
                    key = row["case"], row["mapping"], row["variant"], diag
                    fields = measure.SYNTHETIC if row["mapping"] == "synthetic" else measure.GRAPH
                    counters = measure.probe.COUNTERS if diag else ()
                    sample = measure.decode(row, (*fields, *measure.CONFIG, *counters))
                    if expected.setdefault(key, sample) != sample:
                        raise ValueError(f"inconsistent phase output for {key}")
    return expected


def collect(expected, invoke):
    variants = tuple(BINARY)
    rotations = [tuple(variants[(i+k) % 4] for i in (0, 1, 3, 2)) for k in range(4)]
    orders = rotations + [r[::-1] for r in rotations]
    groups = [(confirm.CASES, "synthetic"), *[((case,), m) for case, m in measure.probe.CONDITIONS]]
    diagnostics, blocks, samples = [], [], defaultdict(list)
    for diag in (True, False):
        for cases, mapping in groups:
            for block, order in enumerate([variants] if diag else orders):
                i = block % len(SEEDS)
                layouts = confirm.LAYOUTS
                for layout in layouts[i:] + layouts[:i]:
                    times = {}
                    for variant in order:
                        rows = invoke(layout, cases, mapping, variant, diag)
                        for case, item in zip(cases, rows, strict=True):
                            row = item.copy()
                            elapsed = None if diag else row.pop("elapsed_ns")
                            key = case, mapping, BINARY[variant], diag
                            if row != expected[key]:
                                raise ValueError(f"changed diagnostics or output for {key}")
                            if diag:
                                row.update(layout=layout, case=case, mapping=mapping, variant=variant)
                                if mapping == "synthetic":
                                    row["rounds"] = row["requests"]
                                diagnostics.append(tuple(row.get(k) for k in DIAG))
                            elif type(elapsed) is int and elapsed > 0:
                                times[case, variant] = elapsed
                            else:
                                raise ValueError("invalid elapsed time")
                    if diag:
                        continue
                    for index, variant in enumerate(order):
                        for case in cases:
                            key = layout, case, mapping, variant
                            row = expected[case, mapping, BINARY[variant], False]
                            elapsed = times[case, variant]
                            ratios = tuple(times[case, v] / elapsed for v in ("ordered", "matched"))
                            blocks.append((*key, block, index, row.get("requests", row.get("rounds")),
                                           row["checksum"], elapsed, *ratios))
                            samples[key].append(ratios)
    summaries = [(*key, *(x for series in zip(*rows, strict=True)
                          for x in (median(series), sum(v > 1 for v in series)))) for key, rows in samples.items()]
    return {"blocks.csv": confirm.render(TIME, blocks), "diagnostics.csv": confirm.render(DIAG, diagnostics),
            "medians.csv": confirm.render(SUMMARY, summaries)}


def manifest(builds, refs, tables):
    for layout, info in builds.items():
        validate(layout, info, refs)
    if set(builds) != set(SEEDS) or len({h for b in builds.values() for h in b["binaries"].values()}) != 6:
        raise ValueError("missing or duplicate first build")
    record = dict(cpu=6, driver=digest(Path(__file__)), first=builds,
                  phase={k: sha256(confirm.encode(v)).hexdigest() for k, v in refs.items()},
                  tables={name: sha256(data).hexdigest() for name, data in tables.items()})
    return confirm.encode(dict(record, checksum=sha256(confirm.encode(record)).hexdigest()))


def check(output, reference=confirm.REFERENCE):
    refs = confirm.references(reference)
    saved = (output / "provenance.json").read_bytes()
    builds = json.loads(saved, object_pairs_hook=unique)["first"]
    expected = templates(reference, refs)
    with (output / "blocks.csv").open() as stream:
        reader = csv.DictReader(stream)

        def replay(layout, cases, mapping, variant, diag):
            rows = []
            for case in cases:
                sample = expected[case, mapping, BINARY[variant], diag].copy()
                if not diag:
                    sample["elapsed_ns"] = int(next(reader, {"elapsed_ns": "0"})["elapsed_ns"])
                rows.append(sample)
            return rows

        tables = collect(expected, replay)
    if (saved != manifest(builds, refs, tables)
            or any((output / name).read_bytes() != data for name, data in tables.items())):
        raise ValueError("changed first probe tables or provenance")


def run(source, first, old, inputs, output, reference=confirm.REFERENCE):
    confirm.pin_check()
    confirm.LOCK.parent.mkdir(parents=True, exist_ok=True)
    with confirm.LOCK.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        refs = confirm.references(reference)
        probe, builds = preflight(source, first, old, inputs, refs)
        before = manifest(builds, refs, {})
        output.mkdir(parents=True)

        def invoke(layout, cases, mapping, variant, diag):
            confirm.pin_check()
            folder = first / layout if variant == "first" else old[layout]
            binary = BINARY[variant]
            if mapping == "synthetic":
                return probe.synthetic(folder, binary, diag)
            return [probe.graph(folder, inputs, binary, cases[0], mapping, diag)]

        tables = collect(templates(reference, refs), invoke)
        confirm.pin_check()
        if manifest(preflight(source, first, old, inputs, refs)[1], refs, {}) != before:
            raise ValueError("changed source or builds")
    for name, data in tables.items():
        (output / name).write_bytes(data)
    (output / "provenance.json").write_bytes(manifest(builds, refs, tables))
    check(output, reference)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    compile_first = commands.add_parser("build")
    live = commands.add_parser("run")
    offline = commands.add_parser("check")
    for command in (compile_first, live, offline):
        command.add_argument("--reference", type=Path, default=confirm.REFERENCE)
        if command is not offline:
            command.add_argument("source", type=Path)
            command.add_argument("first", type=Path)
    compile_first.add_argument("--layout", choices=SEEDS)
    live.add_argument("phase", nargs=3, type=Path)
    live.add_argument("inputs", type=Path)
    for command in (live, offline):
        command.add_argument("output", type=Path)
    args = parser.parse_args()
    if args.command == "build":
        build(args.source, args.first, confirm.references(args.reference), args.layout)
    elif args.command == "run":
        run(args.source, args.first, dict(zip(SEEDS, args.phase, strict=True)), args.inputs, args.output, args.reference)
    else:
        check(args.output, args.reference)


if __name__ == "__main__":
    main()
