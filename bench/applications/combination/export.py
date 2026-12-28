"""Replay the complete short screen from the isolated source tree into a new directory."""
import argparse
from datetime import datetime
from itertools import pairwise
from pathlib import Path
from statistics import median

from bench.applications.optimization import build, control
from bench.applications.records import decode, file_hash, require, unseal
from bench.applications.reread import quick, trial
from bench.applications.reread.screen_results import rows
from bench.stamp import paired, runner
import decision
import prepare
import screen
import updates


def schedule(root):
    for name in screen.ORDER:
        yield f"main-{name}", dict(comparison=name, stage="main", pairs=6, long=False)
    for left, right in screen.DIRECT:
        yield f"direct-{left}", dict(comparison=right, left=left, stage="main", pairs=6, long=False)
    for name in ("aa", *screen.COMBOS):
        yield f"guard-{name}", dict(comparison=name, stage="guard", pairs=6, long=False)
    # Reconstruct the required subsets from the initial pairs, including the shared A/A.
    yield from decision.confirm(root)


def labels(block, options):
    right = options["comparison"]
    return dict(block=block, left=options.get("left", "baseline"), right="baseline" if right == "aa" else right)


def windows(root, receipts):
    settings = None
    intervals = []
    blocks = []
    for receipt in receipts:
        directory = receipt.parent
        if directory.parent == root/"quick":
            before, after = (runner.read(directory/(k+".gz")) for k in ("before", "after"))
        else:
            record = unseal(decode((directory/"environment.json").read_bytes()))
            before, after = record["before"], record["after"]
        if settings is None:
            settings = paired.fixed(before)
        require(paired.fixed(before) == settings == paired.fixed(after), f"different HX90 settings in {directory}")
        start, end = (datetime.fromisoformat(item["utc"]) for item in (before, after))
        require(start.tzinfo and end.tzinfo and start < end, f"invalid time window in {directory}")
        intervals.append((start, end))
        blocks.append(dict(block=str(directory.relative_to(root)), start=start.isoformat(), end=end.isoformat(),
                           seconds=(end-start).total_seconds()))
    require(all(a[1] <= b[0] for a, b in pairwise(sorted(intervals))), "overlapping measurement windows")
    return sorted(blocks, key=lambda block: datetime.fromisoformat(block["start"]))


def update_rows(root, left, right):
    timings = screen.update(root, left, right, collect=False)
    directory = root/"updates"/f"{left}-to-{right}"
    diagnostics = {}
    for side, variant in (("left", left), ("right", right)):
        lines = (directory/f"diag-{variant}.jsonl").read_bytes().splitlines()
        diagnostics[side] = {row["case"]: row for row in map(decode, lines)}
    for case in updates.CASES:
        group = [row for row in timings if row["case"] == case]
        require(len(group) == updates.PAIRS, "incomplete update timing")
        record = dict(left=left, right=right, case=case, pairs=len(group))
        for key in ("left_ns", "right_ns", "speed"):
            record[key] = median(row[key] for row in group)
        # Use the model for field names only. Publish the verified observations.
        counters = updates.model(case, left).keys()
        for side, observations in diagnostics.items():
            record.update({side+"_"+key: observations[case][key] for key in counters})
        yield record


def verify_source(root):
    # An archive has no .git, so the recorded revision can belong to the enclosing checkout.
    # Compare the patched tree to the pinned base and the release inputs by content.
    prepare.verify()
    origin = unseal(decode((root/"source.json").read_bytes()))["origin"]
    require(origin["sources"] == build.sources(), "different release sources")


def verify(root):
    verify_source(root)
    screen.manifest(root)

    tables = dict(pairs=[], medians=[], loops=[], updates=[])
    receipts = []
    for block, options in schedule(root):
        directory = root/"quick"/block
        require(runner.read(directory/"options.gz") == options, f"wrong options in {block}")
        quick.process(root, directory)
        receipts.append(directory/"complete.gz")
        common = labels(block, options)
        samples = rows(directory/"pairs.csv")
        tables["pairs"].extend(dict(**common, **row) for row in samples)
        for row in decision.summarize(samples, options).values():
            tables["medians"].append(dict(**common, comparison=options["comparison"], stage=options["stage"], **row))
    tables["decisions"] = list(decision.decisions(root))

    for variant in screen.VARIANTS[1:]:
        directory = root/"micro"/variant
        trial.verify(root, directory)
        receipts.append(directory/"complete.json")
        for row in rows(directory/"loops.csv"):
            require(row["variant"] == variant and row["pairs"] == "6", "wrong loop comparison")
            tables["loops"].append(row)
    for left, right in screen.SYNTHETIC:
        tables["updates"].extend(update_rows(root, left, right))
        receipts.append(root/"updates"/f"{left}-to-{right}"/"complete.gz")

    actual = {entry for suite in ("quick", "micro", "updates") for entry in (root/suite).iterdir()}
    require(actual == {path.parent for path in receipts}, "unexpected measurement blocks")
    tables["windows"] = windows(root, receipts)
    tables["hashes"] = [dict(path=str(path.relative_to(root)), sha256=file_hash(path))
                        for path in (root/"comparison.json", *receipts)]
    return tables


def write(out, tables):
    out.mkdir(parents=True)
    for name, records in tables.items():
        control.write(out/(name+".csv"), records)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    root, out = args.root.resolve(), args.out.resolve()
    require(not out.exists() and not out.is_relative_to(root), "choose a new directory outside the measurements")
    write(out, verify(root))
