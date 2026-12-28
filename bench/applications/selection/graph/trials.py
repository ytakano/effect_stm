"""Build and compare fixed-store SS-STM replays of fused STAMP accesses."""

import argparse
import csv
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess

if __package__:
    from .capture import digest
    from .profile_access import unique
else:
    from capture import digest
    from profile_access import unique


HERE = Path(__file__).resolve().parent
FEATURES = dict(ordered="ss-ordered", compact="ss-compact", pick="ss-pick",
                reuse="ss-ordered,ss-reread")
VARIANTS = dict(baseline=("ordered", "normal"), position=("ordered", "marked"),
                compact=("compact", "marked"), pick=("pick", "marked"),
                reuse=("reuse", "normal"), control=("ordered", "normal"),
                link=("ordered", "linked"), reuse_link=("reuse", "linked"))
ROUNDS = {"bayes-small": 512, "bayes-large": 24, "yada-small": 3, "yada-large": 1}
CONDITIONS = [(case, layout) for case in ROUNDS for layout in ("dense", "permuted")]
COMMON = {"slot_first", "slot_hits", "finalize", "cas_attempts"}
COUNTERS = COMMON | {"slot", "position_hits", "rereads", "pending", "link", "revalidate",
                     "revalidate_calls", "loop_prepared", "loop_extensions", "prefetched",
                     "scanned_entries"}


def sources():
    return {name: digest(HERE / name) for name in ("replay.rs", "trials.py")}


def build(source, output):
    output = output.resolve()
    output.mkdir(parents=True)
    record = dict(sources=sources(), features=FEATURES, binaries={},
                  backend=digest(source / "crates/stm-backends/src/ss_stm.rs"),
                  lock=digest(source / "Cargo.lock"),
                  rustc=subprocess.check_output(["rustc", "+stable", "-vV"], text=True),
                  cargo=subprocess.check_output(["cargo", "+stable", "-V"], text=True).strip())
    for name, features in FEATURES.items():
        target = output / f"target-{name}"
        subprocess.run(["cargo", "+stable", "build", "--release", "--locked", "-p",
                        "stm-backends", "--no-default-features", "--features", f"version64,{features}"],
                       cwd=source, env={**os.environ, "CARGO_TARGET_DIR": str(target)}, check=True)
        deps = target / "release/deps"
        cmd = ["rustc", "+stable", "--edition=2024", "-O", "-D", "warnings",
               "-L", f"dependency={deps}", HERE / "replay.rs"]
        for crate in ("stm_spi", "stm_backends"):
            [lib] = deps.glob(f"lib{crate}-*.rlib")
            cmd.extend(["--extern", f"{crate}={lib}"])
        test = target / "test"
        subprocess.run([*cmd, "--test", "-o", test], check=True)
        subprocess.run([test], check=True)
        subprocess.run([*cmd, "-o", output / name], check=True)
        record["binaries"][name] = digest(output / name)
    if record["sources"] != sources():
        raise ValueError("changed replay source during build")
    (output / "build.json").write_text(json.dumps(record, indent=2) + "\n")


def valid_split(expected):
    suffix, saved = expected["suffix_rereads"], expected["suffix_saved"]
    prefix = expected["slot_hits"] - suffix
    # Each compact selection requires at least one duplicate before the split.
    return (expected["initial_2a"] <= min(prefix, expected["transactions"])
            and (expected["initial_2a"] or not expected["initial_saved"])
            and expected["initial_saved"] <= saved <= expected["saved"] <= expected["revalidate"]
            and suffix <= saved and bool(suffix) == bool(saved)
            and prefix <= expected["saved"] - saved)


def preflight(binaries, inputs):
    release, manifest = binaries / "build.json", inputs / "inputs.json"
    build_info, traces = [json.loads(p.read_bytes(), object_pairs_hook=unique)
                          for p in (release, manifest)]
    if (build_info["sources"] != sources() or build_info["features"] != FEATURES
            or build_info["binaries"] != {name: digest(binaries / name) for name in FEATURES}):
        raise ValueError("changed build")
    if traces.keys() != {f"{case}.{layout}" for case, layout in CONDITIONS}:
        raise ValueError("unexpected input set")
    numeric = COMMON | {"transactions", "checksum", "revalidate", "saved",
                        "suffix_rereads", "suffix_saved", "initial_2a", "initial_saved"}
    for name, expected in traces.items():
        if (expected.keys() != numeric | {"sha256", "source_sha256"}
                or any(type(expected[k]) is not int or expected[k] < 0 for k in numeric)
                or not expected["transactions"] or not valid_split(expected)
                or not re.fullmatch("[a-f0-9]{64}", expected["source_sha256"])
                or expected["sha256"] != digest(inputs / f"{name}.bin")):
            raise ValueError(f"invalid input: {name}")
    for case in ROUNDS:
        for key in numeric - {"checksum"} | {"source_sha256"}:
            if traces[f"{case}.dense"][key] != traces[f"{case}.permuted"][key]:
                raise ValueError(f"{case}: inconsistent {key} between mappings")
    return dict(build=build_info, build_sha256=digest(release),
                inputs=traces, inputs_sha256=digest(manifest))


def check_diag(row, expected, variant):
    hits, reused, positions = row["slot_hits"], row["rereads"], row["position_hits"]
    suffix = expected["suffix_rereads"], expected["suffix_saved"]
    # Each repeat sees at least one entry, whether or not it was reused.
    saved = expected["revalidate"] - row["revalidate"]
    scanned = sum(row[k] for k in ("slot", "pending", "link", "revalidate", "finalize"))
    if (any(row[k] != expected[k] for k in COMMON)
            or any(row[k] for k in ("loop_prepared", "loop_extensions", "prefetched"))
            or row["revalidate_calls"] != row["slot_first"] + hits - reused
            or row["scanned_entries"] != scanned or row["slot"] < hits
            or not positions <= reused <= hits
            or not reused <= saved <= expected["saved"] - (hits - reused)
            or (not reused and saved) or (reused == hits and saved != expected["saved"])
            or (variant in ("baseline", "control", "link") and reused)
            or (variant == "compact" and (reused, saved) != suffix)
            or (variant in ("position", "pick") and (reused > suffix[0] or saved > suffix[1]))
            or (variant == "pick" and saved < expected["initial_saved"])
            or (variant == "position" and positions != reused)
            or (variant in ("reuse", "reuse_link") and (positions or reused != hits))):
        raise ValueError(f"{variant}: inconsistent diagnostics {row}")


def invoke(binaries, path, expected, variant, kind, rounds):
    name, mode = VARIANTS[variant]
    raw = subprocess.check_output([binaries / name, path, mode, kind, str(rounds)])
    row = json.loads(raw, object_pairs_hook=unique)
    ref = dict(ordered=name != "compact", compact=name == "compact", pick=name == "pick",
               reread=name == "reuse", mode=mode, transactions=expected["transactions"],
               checksum=expected["checksum"], rounds=rounds)
    metrics = COUNTERS if kind == "diag" else {"elapsed_ns"}
    if (row.keys() != ref.keys() | metrics
            or any(type(row[k]) is not type(v) or row[k] != v for k, v in ref.items())
            or any(type(row[k]) is not int or row[k] < 0 for k in metrics)):
        raise ValueError(f"{path} {variant}: invalid {kind} output {row}")
    if kind == "diag":
        check_diag(row, expected, variant)
    elif not row["elapsed_ns"]:
        raise ValueError("zero elapsed time")
    return row


def order(block):
    variants = tuple(VARIANTS)
    return [variants[(i + block) % len(variants)] for i in (0, 1, 7, 2, 6, 3, 5, 4)]


def compare_diagnostics(name, diag, expected, dense):
    if diag["baseline"] != diag["control"]:
        raise ValueError(f"{name}: inconsistent control diagnostics")
    if not expected["initial_2a"] and any(diag["pick"][k] != diag["position"][k] for k in COUNTERS):
        raise ValueError(f"{name}: pick differs from position without a compact selection")
    # Linking only shortens the write-to-read lookup. Version reuse is independent.
    if not (diag["baseline"]["link"] == diag["reuse"]["link"]
            >= diag["link"]["link"] == diag["reuse_link"]["link"]):
        raise ValueError(f"{name}: inconsistent link scans")
    for key in ("pending", "slot"):
        if any(diag[v][key] != diag["baseline"][key] for v in ("reuse", "link", "reuse_link")):
            raise ValueError(f"{name}: inconsistent {key} scans")
    # The permutation preserves collisions modulo 64 but changes slot order.
    if dense is not None:
        for variant in VARIANTS:
            for key in COUNTERS - {"pending", "scanned_entries"}:
                if dense[variant][key] != diag[variant][key]:
                    raise ValueError(f"{name} {variant}: inconsistent {key} between mappings")


def measure(binaries, inputs, output):
    cpus = os.sched_getaffinity(0)
    if len(cpus) != 1:
        raise ValueError("pin to one CPU with taskset")
    record = preflight(binaries, inputs)
    output.mkdir(parents=True)
    diagnostics, blocks, medians = [], [], []
    dense = {}
    for case, mapping in CONDITIONS:
        label = dict(case=case, mapping=mapping)
        name = f"{case}.{mapping}"
        args = (binaries, inputs / f"{name}.bin", record["inputs"][name])
        diag = {v: invoke(*args, v, "diag", 1) for v in VARIANTS}
        compare_diagnostics(name, diag, record["inputs"][name], dense.get(case))
        if mapping == "dense":
            dense[case] = diag
        diagnostics.extend(dict(**label, variant=v, **row) for v, row in diag.items())
        rounds = ROUNDS[case]
        samples = {v: [] for v in VARIANTS}
        for block in range(len(VARIANTS)):
            times = {v: invoke(*args, v, "time", rounds)["elapsed_ns"] for v in order(block)}
            for index, (v, elapsed) in enumerate(times.items()):
                row = dict(**label, variant=v, block=block, order=index, rounds=rounds,
                           elapsed_ns=elapsed, ns=elapsed / rounds, speed=times["baseline"] / elapsed)
                samples[v].append(row)
                blocks.append(row)
        for v, rows in samples.items():
            speeds = [r["speed"] for r in rows]
            position = [p["elapsed_ns"] / r["elapsed_ns"]
                        for p, r in zip(samples["position"], rows, strict=True)]
            medians.append(dict(**label, variant=v, ns=median(r["ns"] for r in rows),
                                speed=median(speeds), speed_min=min(speeds), speed_max=max(speeds),
                                wins=sum(s > 1 for s in speeds), position_speed=median(position),
                                position_min=min(position), position_max=max(position),
                                position_wins=sum(s > 1 for s in position)))
    if record != preflight(binaries, inputs) or cpus != os.sched_getaffinity(0):
        raise ValueError("measurement inputs or CPU changed")
    record.update(cpu=next(iter(cpus)), tables={})
    for name, rows in (("diagnostics", diagnostics), ("blocks", blocks), ("medians", medians)):
        path = output / f"{name}.csv"
        with path.open("x", newline="") as stream:
            writer = csv.DictWriter(stream, rows[0].keys(), lineterminator="\n")
            writer.writeheader()
            writer.writerows(rows)
        record["tables"][path.name] = digest(path)
    (output / "provenance.json").write_text(json.dumps(record, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    compile_cmd = commands.add_parser("build")
    compile_cmd.add_argument("source", type=Path)
    compile_cmd.add_argument("binaries", type=Path)
    run = commands.add_parser("measure")
    run.add_argument("binaries", type=Path)
    run.add_argument("inputs", type=Path)
    run.add_argument("output", type=Path)
    args = parser.parse_args()
    if args.command == "build":
        build(args.source, args.binaries)
    else:
        measure(args.binaries, args.inputs, args.output)
