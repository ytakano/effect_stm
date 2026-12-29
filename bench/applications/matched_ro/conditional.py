"""Screen the conditional-write pilot after first_read.eligibility verifies the raw runs."""
import argparse
from decimal import Decimal
from itertools import combinations, product
from math import isfinite
from pathlib import Path

from ..first_read import series, tables
from ..records import digest, require
from . import check

CASES = (("intruder", 1, 7), ("labyrinth", 1, 7), ("vacation", 1, 7))


def releases(directory):
    """Only the source, generator and linked artifacts may vary between pilots."""
    settings, sources, binaries, release_ids = set(), {}, set(), set()
    for study in ("pilot", "conditional"):
        root = directory/study/"stamp-mutex"
        require({p.name for p in root.glob("*.json.gz")} == {f"{layout}.json.gz" for layout in check.LAYOUTS},
                f"wrong layouts in {study}")
        for layout in check.LAYOUTS:
            header = check.read(root/f"{layout}.json.gz")["header"]
            build = header.pop("build")
            release = header.pop("release")
            binary, short = build.pop("binary_sha256"), build.pop("short_sha256")
            source = build.pop("source_sha256"), build.pop("generator_sha256")
            require(header.pop("layout") == layout and header["suite"] == "pilot"
                    and header["candidate"] == "pair-ro" and header["blocks"] == 4
                    and all(map(series.sha256, (header["schedule"], release, binary, short, *source))),
                    f"wrong pilot header {study}/{layout}")
            settings.add(digest([header, build]))
            require(source == sources.setdefault(study, source) and binary not in binaries
                    and release not in release_ids, f"mixed or repeated build {study}/{layout}")
            binaries.add(binary)
            release_ids.add(release)
    require(len(settings) == 1
            and all(a != b for a, b in zip(sources["pilot"], sources["conditional"])),
            "expected different sources and generators with identical pilot settings")


def screen(path):
    comparisons, bounds = {}, {}
    for case, row in check.rows(path):
        key = case, row["layout"], row["left"], row["right"]
        require(key not in comparisons and row["n"] == "4", f"duplicate or incomplete comparison {key}")
        require(all(isfinite(float(v)) for k, v in row.items()
                    if v and k not in ("suite", "app", "layout", "left", "right")), f"invalid number {key}")
        # The Mutex has no attempt limit, so its comparisons have no limit delta.
        metrics = row
        if row["left"] == "mutex":
            require(row["limit"] == "", f"unexpected Mutex limit {key}")
            metrics = dict(row, limit="0")
        bounds[key] = check.guardrails(metrics)
        comparisons[key] = row
    expected = {(c, l, a, b) for c, l, (a, b) in product(CASES, check.LAYOUTS, combinations(check.ARMS, 2))}
    require(comparisons.keys() == expected, "wrong pilot comparisons")

    report = []
    for case in CASES:
        matched = [comparisons[case, l, "matched-ro", "pair-ro"] for l in check.LAYOUTS]
        ordered = [bounds[case, l, "ordered", "pair-ro"] for l in check.LAYOUTS]
        checks = {key: all(row[key] for row in ordered) for key in ordered[0]}
        speed = [Decimal(row["speed"]) for row in matched]
        p99 = [Decimal(row["p99"]) for row in matched]
        speed_wins, speed_1pct = sum(v > 1 for v in speed), sum(v >= Decimal("1.01") for v in speed)
        p99_wins, p99_1pct = sum(v < 1 for v in p99), sum(v <= Decimal(".99") for v in p99)
        improves = (speed_wins == 3 and speed_1pct >= 2) or (p99_wins == 3 and p99_1pct >= 2)
        app, variant, workers = case
        control = app == "vacation"
        report.append(dict(app=app, variant=variant, workers=workers, control=control,
                           speed_wins=speed_wins, speed_1pct=speed_1pct, p99_wins=p99_wins,
                           p99_1pct=p99_1pct, **checks,
                           follow_up=not control and improves and all(checks.values())))
    return tables.csv_bytes(report)


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--data", type=Path, default=check.DATA, help="root of the study directories and saved tables")
    cli.add_argument("--out", type=Path, help="write a new CSV instead of checking conditional/screen.csv")
    args = cli.parse_args(argv)
    releases(args.data)
    root = args.data/"conditional"
    output = screen(root/"eligibility/comparisons.csv")
    if args.out:
        with args.out.open("xb") as stream:
            stream.write(output)
    else:
        require(output == (root/"screen.csv").read_bytes(), "different conditional pilot screen")


if __name__ == "__main__":
    main()
