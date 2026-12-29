"""Replay additional Bayes seeds and Yada angles with the phase binaries."""

import argparse
from collections import defaultdict
import csv
import fcntl
from hashlib import sha256
import io
import json
from pathlib import Path
import re
from statistics import median
import subprocess
import sys

if __package__:
    from . import confirm, measure
else:
    import confirm
    import measure

if __package__ and "." in __package__:
    from ..selection.graph import encode, profile_access, sensitivity, trials
else:
    sys.path.insert(0, str(confirm.HERE.parent))
    from selection.graph import encode, profile_access, sensitivity, trials

PROFILE = trials.HERE / "data/sensitivity.csv"
LAYOUTS = confirm.LAYOUTS
VARIANTS = ("ordered", "phase", "matched", "control")
COMMON = (*measure.GRAPH, *measure.CONFIG)
DIAG = (*COMMON, *sorted(trials.COUNTERS))
TIME = (*COMMON, "elapsed_ns")
LABELS = ("layout", "case", "variant")
NUMERIC = trials.COMMON | {"transactions", "checksum", "revalidate", "saved", "suffix_rereads",
                          "suffix_saved", "initial_2a", "initial_saved"}


def profiles():
    with PROFILE.open() as stream:
        rows = list(csv.DictReader(stream))
    if [(r["case"], r["args"]) for r in rows] != list(sensitivity.CASES.items()):
        raise ValueError("unexpected sensitivity inputs")
    return {r["case"]: r for r in rows}


def validate(inputs):
    published = profiles()
    if list(inputs) != list(published):
        raise ValueError("unexpected input order")
    for case, row in inputs.items():
        ref = published[case]
        required = dict(source_sha256=ref["sha256"], transactions=int(ref["transactions"]),
                        revalidate=int(ref["read_entries"]), saved=int(ref["saved_entries"]),
                        initial_2a=int(ref["initial_2a"]), initial_saved=int(ref["initial_saved"]))
        if (row.keys() != NUMERIC | {"sha256", "source_sha256"}
                or any(type(row[k]) is not int or row[k] < 0 for k in NUMERIC)
                or any(row[k] != v for k, v in required.items())
                or not re.fullmatch("[a-f0-9]{64}", row["sha256"]) or not trials.valid_split(row)):
            raise ValueError(f"{case}: inconsistent input")


def prepare(source, output):
    output.mkdir(parents=True)
    inputs = {}
    for case, ref in profiles().items():
        path = source / f"{case}.jsonl"
        if trials.digest(path) != ref["sha256"]:
            raise ValueError(f"{case}: changed capture")
        meta = dict(complete=True, sha256=ref["sha256"], transactions=0, reads=0, writes=0)
        with path.open("rb") as stream:
            for line in stream:
                _, ops, _ = profile_access.decode(line, case.split("-")[0])
                writes = sum(kind == "W" for kind, _, _ in ops)
                meta["transactions"] += 1
                meta["writes"] += writes
                meta["reads"] += len(ops) - writes
        name = f"{case}.permuted"
        data, inputs[case] = encode.encode(path, case, meta)[name]
        if len(data) > 64 * 1024 * 1024:
            raise ValueError(f"{case}: exceeds replay file size limit")
        (output / f"{name}.bin").write_bytes(data)
    validate(inputs)
    (output / "inputs.json").write_bytes(confirm.encode(inputs))


def orders():
    first = [tuple(VARIANTS[(i + k) % 4] for i in (0, 1, 3, 2)) for k in range(4)]
    return first + [order[::-1] for order in first]


def verify_row(row, variant, expected, diag, rounds):
    ref = dict(mode="normal", compact=False, pick=False, ordered=True, reread=False, reuse_min=16,
               reuse_mode=variant if variant in ("phase", "matched") else "off",
               transactions=expected["transactions"], checksum=expected["checksum"], rounds=rounds)
    metrics = trials.COUNTERS if diag else {"elapsed_ns"}
    if (not isinstance(row, dict) or row.keys() != ref.keys() | metrics
            or any(type(row[k]) is not type(v) or row[k] != v for k, v in ref.items())
            or any(type(row[k]) is not int or row[k] < 0 for k in metrics)
            or (not diag and not row["elapsed_ns"])):
        raise ValueError(f"{variant}: invalid replay output")
    if diag:
        trials.check_diag(row, expected, "reuse" if variant == "matched" else "baseline")


def collect(inputs, invoke):
    diagnostics, times, samples, fixed = [], [], defaultdict(list), {}
    for diag in (True, False):
        for case, expected in inputs.items():
            rounds = 1 if diag or case.startswith("yada-") else 24
            for block, order in enumerate([VARIANTS] if diag else orders()):
                offset = block % len(LAYOUTS)
                for layout in LAYOUTS[offset:] + LAYOUTS[:offset]:
                    rows = {}
                    for variant in order:
                        binary = "ordered" if variant == "control" else variant
                        row = invoke(layout, case, binary, diag, rounds)
                        verify_row(row, binary, expected, diag, rounds)
                        rows[variant] = row
                    for position, (variant, row) in enumerate(rows.items()):
                        key = layout, case, variant
                        if diag:
                            # Only matched can change revalidation work. All layouts
                            # and the duplicate ordered execution must agree exactly.
                            counts = tuple(row[k] for k in DIAG)
                            ref = (case, variant == "matched")
                            counters = tuple(row[k] for k in sorted(trials.COUNTERS))
                            if (fixed.setdefault(ref, counters) != counters
                                    or any(row[k] != rows["ordered"][k] for k in ("slot", "pending", "link"))):
                                raise ValueError(f"{key}: inconsistent diagnostics")
                            diagnostics.append((*key, *counts))
                        else:
                            elapsed = row["elapsed_ns"]
                            ratios = tuple(rows[k]["elapsed_ns"] / elapsed for k in ("ordered", "phase"))
                            samples[key].append(ratios)
                            times.append((*key, block, position, *(row[k] for k in TIME), *ratios))
    summaries = []
    for key, pairs in samples.items():
        values = [item for ratios in zip(*pairs, strict=True)
                  for item in (median(ratios), sum(r > 1 for r in ratios))]
        summaries.append((*key, *values))
    return {"diagnostics.csv": confirm.render((*LABELS, *DIAG), diagnostics),
            "blocks.csv": confirm.render((*LABELS, "block", "order", *TIME, "speed", "phase_speed"), times),
            "medians.csv": confirm.render(confirm.SUMMARY, summaries)}


def identity(inputs, refs):
    paths = (Path(__file__), Path(confirm.__file__), Path(measure.__file__), PROFILE,
             Path(encode.__file__), Path(profile_access.__file__), Path(trials.__file__))
    return dict(cpu=6, mapping="permuted", sources={p.name: trials.digest(p) for p in paths},
                phase={k: v["build_sha256"] for k, v in refs.items()}, inputs=inputs)


def preflight(builds, formats, reference):
    inputs = json.loads((formats / "inputs.json").read_bytes(), object_pairs_hook=trials.unique)
    validate(inputs)
    for case, row in inputs.items():
        if trials.digest(formats / f"{case}.permuted.bin") != row["sha256"]:
            raise ValueError(f"{case}: changed input")
    refs = confirm.references(reference)
    for layout, ref in refs.items():
        folder = builds[layout]
        if (trials.digest(folder / "build.json") != ref["build_sha256"]
                or any(trials.digest(folder / name) != ref["build"]["binaries"][name]
                       for name in ("replay-ordered", "replay-phase", "replay-matched"))):
            raise ValueError(f"{layout}: wrong phase build")
    return identity(inputs, refs)


def manifest(record, tables):
    data = dict(record, tables={name: sha256(raw).hexdigest() for name, raw in tables.items()})
    return confirm.encode(dict(data, checksum=sha256(confirm.encode(data)).hexdigest()))


def check(output, reference=confirm.REFERENCE):
    saved = (output / "provenance.json").read_bytes()
    inputs = json.loads(saved, object_pairs_hook=trials.unique)["inputs"]
    validate(inputs)
    readers = {diag: csv.DictReader(io.StringIO((output / name).read_text()))
               for diag, name in ((True, "diagnostics.csv"), (False, "blocks.csv"))}

    def replay(layout, case, binary, diag, rounds):
        row = next(readers[diag], None)
        if row is None:
            raise ValueError("missing replay row")
        return measure.decode(row, DIAG if diag else TIME)

    tables = collect(inputs, replay)
    if (saved != manifest(identity(inputs, confirm.references(reference)), tables)
            or any((output / name).read_bytes() != raw for name, raw in tables.items())):
        raise ValueError("changed replay tables or provenance")


def run(directories, formats, output, reference=confirm.REFERENCE):
    confirm.pin_check()
    builds = dict(zip(LAYOUTS, directories, strict=True))
    confirm.LOCK.parent.mkdir(parents=True, exist_ok=True)
    with confirm.LOCK.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        record = preflight(builds, formats, reference)
        output.mkdir(parents=True)

        def invoke(layout, case, binary, diag, rounds):
            confirm.pin_check()
            cmd = [builds[layout] / f"replay-{binary}", formats / f"{case}.permuted.bin",
                   "normal", "diag" if diag else "time", str(rounds)]
            raw = subprocess.check_output(cmd, pass_fds=(lock.fileno(),))
            return json.loads(raw, object_pairs_hook=trials.unique)

        tables = collect(record["inputs"], invoke)
        confirm.pin_check()
        if preflight(builds, formats, reference) != record:
            raise ValueError("changed phase builds or inputs")
    for name, raw in tables.items():
        (output / name).write_bytes(raw)
    (output / "provenance.json").write_bytes(manifest(record, tables))
    check(output, reference)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    prep = commands.add_parser("prepare")
    prep.add_argument("source", type=Path)
    prep.add_argument("output", type=Path)
    live = commands.add_parser("run")
    live.add_argument("builds", nargs=3, type=Path)
    live.add_argument("formats", type=Path)
    live.add_argument("output", type=Path)
    offline = commands.add_parser("check")
    offline.add_argument("output", type=Path)
    for command in (live, offline):
        command.add_argument("--reference", type=Path, default=confirm.REFERENCE)
    args = parser.parse_args()
    if args.command == "prepare":
        prepare(args.source, args.output)
    elif args.command == "run":
        run(args.builds, args.formats, args.output, args.reference)
    else:
        check(args.output, args.reference)
