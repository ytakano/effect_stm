"""Probe the original STAMP calls from the isolated contiguous source tree."""
import argparse
from collections import defaultdict
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from bench.applications.optimization import build as shared, control
from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.reread.screen_results import rows
from bench.applications.runner import save
from bench.stamp import runner

if __package__:
    from . import challenge, evidence, prepare, run
else:
    import challenge, evidence, prepare, run

HERE = Path(__file__).resolve().parent
PROBE = HERE/"transactions.rs"
STAMP = Path("crates/stm-bench/src/stamp")
CONSTANTS = {"labyrinth": "WORDS STAGE WORKERS HEAD PUBLISHED N BUDGET",
             "kmeans": "POINTS DIMS WIDTH MAX_CLUSTERS NEXT MEMBERS SUMS N BUDGET"}
CASES = [("copy_grid", 8, 27), ("aggregate", 17, 40), ("load", 1, 3)]
COUNTS = ("slot_first", "slot_hits", "loop_prepared", "loop_extensions", "prefetched",
          "revalidate_calls", "revalidate", "cas_attempts", "scanned_entries", "checksum")
# The second name in A/A is a trace label. Both point to the same executable.
PLANS = {"ordered-aa": ("ordered", "ordered-aa"), "static": ("ordered", "static"),
         "adaptive": ("ordered", "adaptive"), "static-adaptive": ("static", "adaptive")}


def render(stamp=STAMP):
    text = PROBE.read_text()
    for app, names in CONSTANTS.items():
        source = (stamp/(app+".rs")).read_text()
        marker = "// INSERT "+app
        require(source.count("stm::stm_module! {") == text.count(marker) == 1, "ambiguous STAMP module")
        start = source.index("stm::stm_module! {")
        dsl = source[start:source.index("\n}\n", start)+2]
        lines = [next(line for line in source.splitlines() if line.startswith("const "+key+":"))
                 for key in names.split()]
        text = text.replace(marker, "\n".join([*lines, dsl]))
    return text


def physical(side):
    return "ordered" if side == "ordered-aa" else side


def expected(case, side, diagnostic):
    name, n, positions = case
    variant = physical(side)
    require(case in CASES and variant in run.BUILD_CPUS, "unexpected transaction")
    selected = variant != "ordered"
    base = 2051 if name == "aggregate" else 0
    cells = list(range(1, 1+(3248 if name == "copy_grid" else 2731)))
    requests = 1 if diagnostic else 512*512
    sums = [sum(cells[i:i+n]) for i in range(base, base+n*positions, n)]
    cycles, rest = divmod(requests, positions)
    checksum = sums[-1] if diagnostic else cycles*sum(sums)+sum(sums[:rest])
    row = {"case": name, "n": n, "stop": positions, "ordered": True, "position": True,
           "static": selected, "adaptive": variant == "adaptive", "loop_prefetch": selected,
           "index": "none", "reread": False, "selective": False,
           "requests": requests, "checksum": checksum, "cells": cells}
    if diagnostic:
        hints = n if selected and n >= 8 else 0
        scans = 0 if hints else n*(n-1)//2
        row.update(slot_first=n, slot_hits=0, loop_prepared=hints, loop_extensions=0,
                   prefetched=hints, revalidate_calls=n-hints, revalidate=scans,
                   cas_attempts=0, scanned_entries=scans)
    return row


def executable(root, side):
    require(physical(side) in run.BUILD_CPUS, "unknown variant")
    return root/"transactions-bin"/physical(side)


def builder(root):
    module = challenge.fresh()
    module.PROBE = root/"transactions-bin/transactions.rs"
    module.executable = executable
    return module


def binding(root, sides):
    module = builder(root)
    require(module.PROBE.read_text() == render(), "changed generated STAMP source")
    return dict(**module.binding(root, tuple(map(physical, sides))), template=file_hash(PROBE),
                helper=file_hash(challenge.__file__), transactions=file_hash(__file__))


def driver():
    module = challenge.fresh()
    module.CASES, module.COUNTS = CASES, COUNTS
    module.VARIANTS = (*run.BUILD_CPUS, "ordered-aa")
    module.expected, module.executable, module.binding = expected, executable, binding
    return module


def build(root):
    module = builder(root)
    module.PROBE.parent.mkdir(exist_ok=True)
    if not module.PROBE.exists():
        with module.PROBE.open("x") as f:
            f.write(render())
    require(module.PROBE.read_text() == render(), "changed generated STAMP source")
    for variant in run.BUILD_CPUS:
        module.build(root, variant)
        binding(root, (variant,))
        result = subprocess.run(["taskset", "-c", "2", executable(root, variant), "diag"],
                                check=True, stdout=subprocess.PIPE, timeout=120, pass_fds=runner.PASS_FDS)
        driver().check([decode(line) for line in result.stdout.splitlines()], variant, True)
        print(variant, "diagnostics passed", flush=True)


def verify(root, directory, pairs):
    meta = unseal(decode((directory/"complete.json").read_bytes()))
    require((meta["left"], meta["right"]) == PLANS[directory.name] and meta["pairs"] == pairs,
            "wrong transaction comparison or phase")
    return driver().verify(root, directory)


def collect(root, comparison, repeat):
    _, prefix, count = evidence.PHASES[int(repeat)]
    directory = root/(prefix+"transactions")
    names = [comparison] if comparison else list(PLANS)
    require(all(not (directory/name).exists() for name in names), "transaction run already exists")
    for name in names:
        print(directory/name, count, "pairs", flush=True)
        driver().collect(root, directory/name, *PLANS[name], pairs=count)


def tables(root, receipts):
    result = defaultdict(list)
    for phase, prefix, count in evidence.PHASES:
        base = root/(prefix+"transactions")
        require(base.is_dir() and {p.name for p in base.iterdir()} == PLANS.keys(), "incomplete comparisons")
        for name, (left, right) in PLANS.items():
            path = base/name
            receipts[str(path.relative_to(root))] = file_hash(path/"complete.json")
            summary = verify(root, path, count)
            labels = dict(phase=phase, comparison=name, pairs=count, left=left, right=physical(right))
            for table, data in (("transactions", summary), ("pairs", rows(path/"pairs.csv")),
                                ("diagnostics", rows(path/"diagnostics.csv"))):
                for item in data:
                    row = dict(item, **labels)
                    row["words"], row["positions"] = row.pop("n"), row.pop("stop")
                    if table == "transactions":
                        row["speed_low"] = row.pop("speed_lo", None)
                        row["speed_high"] = row.pop("speed_hi", None)
                    if table == "diagnostics":
                        row["side"] = "left" if row["variant"] == left else "right"
                        row["variant"] = physical(row["variant"])
                    result[table].append(row)
    for variant in run.BUILD_CPUS:
        exe = executable(root, variant)
        result["builds"].append(dict(variant=variant, executable=file_hash(exe),
                                     probe=file_hash(exe.with_suffix(".json")), text_bytes=evidence.text_bytes(exe),
                                     release=file_hash(root/"bin"/variant/"build.json")))
    return result


def export(root, out):
    require(not out.exists(), "output directory already exists")
    receipts = {}
    data = tables(root, receipts)
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp)/"tables"
        for name, records in data.items():
            control.write(stage/(name+".csv"), records)
        require(all(file_hash(root/key/"complete.json") == digest for key, digest in receipts.items()),
                "changed transaction receipts")
        files = ("transactions.py", "transactions.rs", "patterns.py", "challenge.py", "contiguous.md")
        meta = dict(run=root.name, policy="contiguous", base_revision=prepare.REV, receipts=receipts,
                    binding=binding(root, run.BUILD_CPUS), generated=file_hash(builder(root).PROBE),
                    source=file_hash(root/"source.json"), preflight=file_hash(root/"preflight.json"),
                    stamp={app: file_hash(STAMP/(app+".rs")) for app in CONSTANTS},
                    drivers={name: file_hash(HERE/name) for name in files},
                    patches={name: file_hash(HERE/name) for name in prepare.PATCHES["contiguous"]},
                    tables={p.name: file_hash(p) for p in sorted(stage.glob("*.csv"))})
        save(stage/"provenance.json", seal(meta))
        require(not out.exists(), "output directory already exists")
        stage.rename(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("build")
    cmd = commands.add_parser("collect")
    cmd.add_argument("comparison", nargs="?", choices=PLANS)
    cmd.add_argument("--repeat", action="store_true")
    commands.add_parser("export").add_argument("out", type=Path)
    args = parser.parse_args(argv)
    root = args.root.resolve()
    runner.MEASUREMENT_LOCK = root.parent/"applications/.measurement.lock"
    with runner.measurement_lock():
        prepare.verify(Path.cwd(), "contiguous")
        run.check_preflight(root)
        record = unseal(decode((root/"source.json").read_bytes()))
        require(record["origin"]["sources"] == shared.sources(), "wrong transaction release")
        if args.action == "build":
            require(shared.freeze(root) == file_hash(root/"source.json"), "changed release")
            build(root)
        elif args.action == "collect":
            collect(root, args.comparison, args.repeat)
        else:
            export(root, args.out.resolve())


if __name__ == "__main__":
    main()
