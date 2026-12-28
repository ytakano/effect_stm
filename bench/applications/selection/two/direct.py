"""Compare 2b to 2a and 2a+2b using the pinned combination releases.

Run from the original patched source tree with that tree on PYTHONPATH.
The release directory is read-only. Each stage uses new measurement blocks.
"""
import argparse
from collections import defaultdict
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
from uuid import UUID, uuid4

from bench.applications.records import decode, file_hash, require
from bench.applications.reread import controls, quick
from bench.stamp import paired, runner

LIVE = Path(__file__).resolve().parents[4]


def archived_modules():
    # The older scripts use bare imports such as "prepare" and "evidence".
    # Keep them local to this driver even during discovery of other studies.
    names = ("build", "decision", "evidence", "export", "prepare", "screen", "updates")
    previous = {k: sys.modules.pop(k) for k in names if k in sys.modules}
    sys.path.insert(0, str(LIVE/"bench/applications/combination"))
    try:
        import evidence
        return evidence
    finally:
        sys.path.pop(0)
        for name in names:
            sys.modules.pop(name, None)
        sys.modules.update(previous)


evidence = archived_modules()
export = evidence.export
decision, screen, updates = export.decision, export.screen, export.updates

LEFT = "ordered"
RIGHTS = ("compact", "compact-ordered")
SUITES = {"synthetic": ("updates", "loops"), "main": ("quick",)}
STAGES = tuple((stage, n) for n in (6, 12) for stage in SUITES)


def preflight(root, run, collect):
    path = run/"preflight.gz"
    require(not run.is_symlink() and not path.is_symlink(), "linked run or preflight")
    export.verify_source(root)
    screen.manifest(root)
    ident = uuid4() if collect else UUID(runner.read(path)["id"])
    record = dict(run=run.name, id=ident.hex, comparison=file_hash(root/"comparison.json"),
                  script=file_hash(__file__), variants=[LEFT, *RIGHTS],
                  checks=len(paired.checks() + paired.diagnostics()))
    if collect:
        run.mkdir(parents=True)
        with runner.measurement_lock():
            for variant in record["variants"]:
                binary = root/"bin"/variant/"stm-bench"
                paired.smoke(binary, paired.identity(binary))
        screen.manifest(root)
        runner.seal(path, record)
        (run/"receipts").mkdir()
    require(ident.version == 4 and runner.read(path) == record, "changed preflight, release or measurement script")
    return file_hash(path)


def read_rows(path):
    return [decode(line) for line in path.read_bytes().splitlines()]


def expected_files(suite, right, n):
    if suite == "quick":
        return {"before.gz", "after.gz", "clock.gz", "options.gz", "complete.gz",
                "reserve-left.gz", "reserve-right.gz", "pairs.csv",
                *(f"group-{i:03}.gz" for i in range(2*n))}
    labels = ["diag", *map(str, range(n))] if suite == "updates" else [f"{i:02}" for i in range(n)]
    return {"environment.before.json", "environment.json", "complete.gz",
            *(f"{label}-{v}.jsonl" for label in labels for v in (LEFT, right))}


def check_files(directory, expected):
    require(not directory.is_symlink() and not directory.parent.is_symlink(), "linked measurement directory")
    entries = list(directory.iterdir())
    require({p.name for p in entries} == expected and all(not p.is_symlink() and p.is_file() for p in entries),
            f"missing, extra or linked file in {directory}")


def loops(root, directory, right, n, collect):
    binaries = {v: root/"bin"/v/"ss_search" for v in (LEFT, right)}
    before = {v: file_hash(path) for v, path in binaries.items()}
    env = directory/"environment.json"
    records = {}
    for rep in range(n):
        for v in reversed(binaries) if rep % 2 else binaries:
            records[rep, v] = directory/f"{rep:02}-{v}.jsonl"

    def receipt():
        return dict(binaries=before, order=[p.name for p in records.values()],
                    files=quick.receipt(directory))

    if collect:
        directory.mkdir(parents=True)
        with runner.measurement_lock(), controls.window(env):
            for (_, v), path in records.items():
                with path.open("xb") as out:
                    subprocess.run(["taskset", "-c", "2", binaries[v], "loops"], stdout=out,
                                   check=True, pass_fds=runner.PASS_FDS, timeout=120)
                controls.check(v, read_rows(path))
        require(before == {v: file_hash(path) for v, path in binaries.items()}, "changed loop binary")
        runner.seal(directory/"complete.gz", receipt())
    check_files(directory, expected_files("loops", right, n))
    require(runner.read(directory/"complete.gz") == receipt(), "changed loop evidence or order")
    controls.snapshot(env)
    data = {}
    for key, path in records.items():
        data[key] = read_rows(path)
        controls.check(key[1], data[key])
    rows = []
    for rep in range(n):
        for a, b in zip(data[rep, LEFT], data[rep, right], strict=True):
            rows.append(dict(left=LEFT, right=right, case=a["pattern"], words=a["words"],
                             pair=rep+1, first="right" if rep % 2 else "left", requests=a["reps"],
                             left_ns=a["elapsed_ns"]/a["reps"], right_ns=b["elapsed_ns"]/b["reps"],
                             speed=a["elapsed_ns"]/b["elapsed_ns"]))
    return rows


def update_pairs(root, directory, right, n, collect):
    if not collect:
        check_files(directory, expected_files("updates", right, n))
    # The archived model uses a module constant for both collection and replay.
    previous = updates.PAIRS
    try:
        updates.PAIRS = n
        return updates.run(directory, {v: root/"writes"/v for v in (LEFT, right)}, collect)
    finally:
        updates.PAIRS = previous


def blocks(run, stage, n):
    for right in RIGHTS:
        for suite in SUITES[stage]:
            yield suite, right, run/suite/f"{n}-{LEFT}-to-{right}"


def options(right, n):
    return dict(comparison=right, left=LEFT, stage="main", pairs=n, long=False)


def receipt_path(run, stage, n):
    return run/"receipts"/f"{stage}-{n}.gz"


def stage_record(run, stage, n, preflight_sha):
    require(file_hash(run/"preflight.gz") == preflight_sha, "preflight changed during measurement")
    receipts = {}
    for suite, right, directory in blocks(run, stage, n):
        check_files(directory, expected_files(suite, right, n))
        path = directory/"complete.gz"
        receipts[str(path.relative_to(run))] = file_hash(path)
    index = STAGES.index((stage, n))
    previous = file_hash(receipt_path(run, *STAGES[index-1])) if index else None
    return dict(preflight=preflight_sha, previous=previous, stage=stage, pairs=n, receipts=receipts)


def check_stage(run, stage, n, preflight_sha):
    path = receipt_path(run, stage, n)
    require(not path.parent.is_symlink() and not path.is_symlink() and path.is_file(),
            "incomplete or linked stage")
    require(runner.read(path) == stage_record(run, stage, n, preflight_sha), "foreign or changed stage")
    for suite, _, directory in blocks(run, stage, n):
        complete = runner.read(directory/"complete.gz")
        files = complete if suite == "quick" else complete["files"]
        require(files == quick.receipt(directory), f"changed measurements in {directory}")


def check_prefix(run, stages, preflight_sha):
    for stage, n in stages:
        check_stage(run, stage, n, preflight_sha)
    receipts = [path/"complete.gz" for stage, n in stages for _, _, path in blocks(run, stage, n)]
    windows = export.windows(run, receipts)
    require([row["block"] for row in windows] == [str(p.parent.relative_to(run)) for p in receipts],
            "wrong measurement order")
    return windows


def collect_stage(root, run, stage, n, preflight_sha):
    index = STAGES.index((stage, n))
    check_prefix(run, STAGES[:index], preflight_sha)
    receipt = receipt_path(run, stage, n)
    require(not receipt.parent.is_symlink() and not receipt.is_symlink() and not receipt.exists(),
            "existing or linked stage")
    for suite, right, directory in blocks(run, stage, n):
        print(directory, flush=True)
        require(not directory.parent.is_symlink() and not directory.is_symlink() and not directory.exists(),
                "existing or linked measurement directory")
        if suite == "quick":
            quick.run(root, directory, **options(right, n))
        elif suite == "updates":
            update_pairs(root, directory, right, n, True)
        else:
            loops(root, directory, right, n, True)
    screen.manifest(root)
    runner.seal(receipt, stage_record(run, stage, n, preflight_sha))


def synthetic_tables(tables, root, suite, directory, right, n):
    is_loop = suite == "loops"
    rows = (loops if is_loop else update_pairs)(root, directory, right, n, False)
    groups = defaultdict(list)
    for row in rows:
        tables["loop-pairs" if is_loop else "update-pairs"].append(dict(block=directory.name, **row))
        groups[row["case"], row.get("words", updates.M)].append(row)
    observations = {}
    for side, v in (("left", LEFT), ("right", right)):
        path = directory/(f"00-{v}.jsonl" if is_loop else f"diag-{v}.jsonl")
        for row in read_rows(path):
            key = (row["pattern"], row["words"]) if is_loop else (row["case"], updates.M)
            observations[side, key] = row
    for key, series in groups.items():
        require([r["pair"] for r in series] == list(range(1, n+1)), "incomplete synthetic series")
        record = dict(block=directory.name, left=LEFT, right=right, case=key[0],
                      **({"words": key[1]} if is_loop else {"m": key[1]}), pairs=n)
        for metric in ("left_ns", "right_ns", "speed"):
            record[metric] = median(row[metric] for row in series)
        ratios = sorted(row["speed"] for row in series)
        record.update(speed_min=ratios[0], speed_max=ratios[-1],
                      speed_lo=ratios[2] if n == 12 else "", speed_hi=ratios[-3] if n == 12 else "")
        fields = (controls.model(*key, LEFT).keys() - {"pattern", "words", "reps", "value"}
                  if is_loop else updates.model(key[0], LEFT).keys())
        for side in ("left", "right"):
            record.update({side+"_"+k: observations[side, key][k] for k in sorted(fields)})
        tables[suite].append(record)


def schedule(run):
    suites = {suite for names in SUITES.values() for suite in names}
    require(not run.is_symlink() and {p.name for p in run.iterdir()} == suites | {"preflight.gz", "receipts"}
            and not any(p.is_symlink() for p in run.iterdir()), "linked or unexpected run contents")
    stages = tuple((stage, n) for stage, n in STAGES if n == 6 or receipt_path(run, stage, n).exists())
    require(stages == STAGES[:len(stages)], "incomplete stage sequence")
    check_files(run/"receipts", {receipt_path(run, stage, n).name for stage, n in stages})
    actual = {p for suite in suites for p in (run/suite).iterdir()}
    plan = [(suite, right, path, n) for stage, n in stages
            for suite, right, path in blocks(run, stage, n)]
    require(actual == {p for _, _, p, _ in plan}, "incomplete or unexpected comparison")
    return plan, stages


def stamp_samples(directory, plan):
    # quick.process verified the measured rows in the order given by this plan.
    groups, _ = quick.plans(**plan)
    first = {(g[0]["pair"]["number"], g[0]["mode"]): g[0]["pair"]["side"] for g in groups}
    samples = export.rows(directory/"pairs.csv")
    for row in samples:
        pair = int(row["pair"])
        row["p99_first"] = first[pair, "all"]
        require(row["first"] == first[pair, "none"] != row["p99_first"], "wrong timing mode order")
    return samples


def verify(root, run, preflight_sha):
    tables = defaultdict(list)
    receipts = []
    entries, stages = schedule(run)
    tables["windows"] = check_prefix(run, stages, preflight_sha)
    for suite, right, directory, n in entries:
        receipts.append(directory/"complete.gz")
        if suite != "quick":
            synthetic_tables(tables, root, suite, directory, right, n)
            continue
        plan = options(right, n)
        require(runner.read(directory/"options.gz") == plan, "unexpected STAMP schedule")
        quick.process(root, directory)
        labels = export.labels(directory.name, plan)
        samples = stamp_samples(directory, plan)
        tables["pairs"].extend(dict(**labels, **row) for row in samples)
        tables["medians"].extend(dict(**labels, **r) for r in decision.summarize(samples, plan).values())
        tables["stamp"].extend(evidence.absolute(directory, directory.name, plan))
        tables["reserve"].extend(evidence.reservation(directory, directory.name, plan))
    evidence_paths = [run/"preflight.gz", *(receipt_path(run, *s) for s in stages), *receipts]
    tables["hashes"] = [dict(path=str(p.relative_to(run)), sha256=file_hash(p)) for p in evidence_paths]
    tables["binaries"] = [dict(variant=v, source=file_hash(root/"source.tar.gz"),
                              stamp=file_hash(root/"bin"/v/"stm-bench"),
                              search=file_hash(root/"bin"/v/"ss_search"), writes=file_hash(root/"writes"/v))
                          for v in (LEFT, *RIGHTS)]
    screen.manifest(root)
    return tables


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("run", type=Path)
    parser.add_argument("stage", choices=("preflight", *SUITES, "export"))
    parser.add_argument("--repeat", action="store_true", help="collect an independent 12-pair block")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    require(not any(p.is_symlink() for p in (args.run, *args.run.parents)), "linked run path")
    root, run = args.root.resolve(), args.run.resolve()
    require(not run.is_relative_to(root) and not root.is_relative_to(run), "separate the two runs")
    require(not args.repeat or args.stage in SUITES, "repeat only a measurement stage")
    require(bool(args.out) == (args.stage == "export"), "use --out only with export")
    runner.MEASUREMENT_LOCK = LIVE/"results/applications/.measurement.lock"
    if args.stage != "export":
        mask = set(range(0, 16, 2)) if args.stage == "preflight" else {0}
        require(os.sched_getaffinity(0) == mask, f"expected CPU mask {sorted(mask)}")
    preflight_sha = preflight(root, run, args.stage == "preflight")
    if args.stage in SUITES:
        collect_stage(root, run, args.stage, 12 if args.repeat else 6, preflight_sha)
    elif args.stage == "export":
        out = args.out.resolve()
        require(not out.exists() and not out.is_relative_to(root) and not out.is_relative_to(run),
                "choose a fresh output directory outside both runs")
        export.write(out, verify(root, run, preflight_sha))


if __name__ == "__main__":
    main()
