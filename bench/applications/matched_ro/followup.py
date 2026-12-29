"""Check Intruder follow-up tables after verifying each STAMP and eligibility summary."""
import argparse
from decimal import Decimal, InvalidOperation
from fractions import Fraction
from itertools import combinations, product
from pathlib import Path
from statistics import median

from ..first_read import tables
from ..records import digest, require
from . import check

FOCUS = tuple(("intruder", v, n) for v in (0, 1) for n in (5, 7))
ARMS = ("mutex", "matched-ro", "split-ro", "pair-ro")
METRICS = ("speed", "p99")


def releases(directory):
    for layout in check.LAYOUTS:
        identities = set()
        for study, suite, blocks in (("conditional", "pilot", 4), ("focus", "focus", 12),
                                     ("isolate", "isolate", 12)):
            header = check.read(directory/study/f"stamp-mutex/{layout}.json.gz")["header"]
            require(header["layout"] == layout and header["suite"] == suite and header["blocks"] == blocks
                    and header["candidate"] == "pair-ro", f"wrong STAMP header {study}/{layout}")
            identities.add((header["release"], digest(header["build"])))
        require(len(identities) == 1, f"changed conditional release {layout}")


def ranks(row, metric):
    try:
        low, median, high = values = tuple(Decimal(row[metric+s]) for s in ("_low", "", "_high"))
    except InvalidOperation as exc:
        raise ValueError(f"invalid {metric} ranks") from exc
    require(all(v.is_finite() for v in values) and 0 < low <= median <= high, f"invalid {metric} ranks")
    return values


def attribution(path):
    comparisons = {}
    for case, row in check.rows(path):
        key = row["layout"], row["left"], row["right"]
        require(case == ("intruder", 1, 7) and row["n"] == "12" and key not in comparisons,
                f"wrong or duplicate isolate comparison {key}")
        comparisons[key] = {metric: ranks(row, metric) for metric in METRICS}
    expected = {(l, a, b) for l, (a, b) in product(check.LAYOUTS, combinations(ARMS, 2))}
    require(comparisons.keys() == expected, "wrong isolate comparisons")

    report = []
    for (left, right), metric in product(combinations(ARMS[1:], 2), METRICS):
        bands = [comparisons[layout, left, right][metric] for layout in check.LAYOUTS]
        lows, medians, highs = zip(*bands)
        if metric == "speed":
            wins, strong = sum(v > 1 for v in medians), sum(v > 1 for v in lows)
        else:
            wins, strong = sum(v < 1 for v in medians), sum(v < 1 for v in highs)
        report.append(dict(left=left, right=right, metric=metric, median_min=min(medians),
                           median_max=max(medians), wins=wins, strong=strong,
                           favorable=wins == len(check.LAYOUTS) and strong >= 2))
    return tables.csv_bytes(report)


def call_metrics(row):
    c = row["counts"]
    attempts, calls, limits, conflicts = (c[k] for k in ("attempts", "calls", "limits", "conflicts"))
    committed = calls - limits
    require(attempts-conflicts == committed > 0 and c["units"] == c["success"] > 0,
            "inconsistent Intruder calls")
    if row["case"]["mode"] == "none":
        return dict(none_attempts_per_call=Fraction(attempts, calls),
                    none_attempts_per_commit=Fraction(attempts, committed),
                    none_limits_per_call=Fraction(limits, calls),
                    none_conflicts_per_attempt=Fraction(conflicts, attempts))
    total, success = row["latency"]["all"], row["latency"]["committed"]
    require(total["n"] == calls and success["n"] == committed and total["p99"] > 0 and success["p99"] > 0,
            "inconsistent latency counts or p99")
    return dict(all_limits_per_call=Fraction(limits, calls), all_p99_ns=total["p99"],
                committed_p99_ns=success["p99"])


def call_rows(phase, layout, records):
    cases, arms, first = (FOCUS, check.ARMS, 25) if phase == "focus" else ((("intruder", 1, 7),), ARMS, 37)
    # A clock retry invalidates every arm of the previous batch.
    last = {r["id"][0]: r["id"][1] for r in records}
    seen, samples = set(), {}
    for record in records:
        index, retry, arm = record["id"]
        if retry != last[index]:
            continue
        require((index, arm) not in seen, "duplicate final arm")
        seen.add((index, arm))
        if arm == "mutex":
            continue
        for row in record["raw"]["data"]:
            spec = row["case"]
            case = spec["app"], spec["variant"], spec["workers"]
            key = case, arm, index
            require(case in cases and spec["seed"] == first+index//2
                    and spec["mode"] == ("none", "all")[index%2] and key not in samples,
                    "wrong or duplicate call sample")
            samples[key] = call_metrics(row)
    require(seen == set(product(range(24), arms))
            and samples.keys() == set(product(cases, arms[1:], range(24))), "incomplete call samples")

    baseline = arms[1]
    for case, arm in product(cases, arms[1:]):
        observations = []
        for index in range(1, 24, 2):
            timed = samples[case, arm, index]
            ref = samples[case, baseline, index]
            ratio = Fraction(timed["committed_p99_ns"], ref["committed_p99_ns"])
            observations.append(dict(samples[case, arm, index-1], **timed, committed_p99_ratio=ratio))
        medians = {k+"_median": float(median(r[k] for r in observations)) for k in observations[0]}
        app, variant, workers = case
        yield dict(phase=phase, app=app, variant=variant, workers=workers, layout=layout, arm=arm,
                   baseline=baseline, n=len(observations), **medians)


def calls(directory):
    report = []
    for phase, layout in product(("focus", "isolate"), check.LAYOUTS):
        records = check.read(directory/phase/f"stamp-mutex/{layout}.json.gz")["records"]
        report.extend(call_rows(phase, layout, records))
    return tables.csv_bytes(report)


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--data", type=Path, default=check.DATA, help="root of the study directories and saved tables")
    cli.add_argument("--out", type=Path, help="write all CSVs to a new directory instead of verifying them")
    args = cli.parse_args(argv)
    releases(args.data)
    reports = {
        args.data/"focus/calls.csv": calls(args.data),
        args.data/"focus/decision.csv": check.decision(args.data/"focus/eligibility", FOCUS),
        args.data/"isolate/attribution.csv": attribution(args.data/"isolate/eligibility/comparisons.csv"),
    }
    if args.out:
        args.out.mkdir(parents=True)
        for path, data in reports.items():
            with (args.out/path.name).open("xb") as stream:
                stream.write(data)
    else:
        for path, data in reports.items():
            require(path.read_bytes() == data, f"different {path.name}")


if __name__ == "__main__":
    main()
