"""Bound the effect of histogram rounding on paired Intruder p99 ratios after replay."""
import argparse
import csv
from fractions import Fraction
from pathlib import Path
from statistics import median

from ..first_read import tables
from ..records import integer, require
from . import check

FIRST = {"focus": 25, "isolate": 37, "request": 49}


def lower(t):
    # Histogram::quantile caps the upper edge at max, still in the same bucket.
    require(integer(t) and 0 < t < 2**64, "invalid p99")
    shift = max(0, t.bit_length()-6)
    return (t >> shift) << shift


def bounds(pairs):
    require(len(pairs) == 12, "expected twelve pairs")
    low, high = [], []
    for a, b in pairs:
        a_min, b_min = lower(a), lower(b)
        low.append(Fraction(b_min, a))
        high.append(Fraction(b, a_min))
    low.sort()
    high.sort()
    return dict(lower_3=float(low[2]), lower_median=float(median(low)), lower_10=float(low[9]),
                upper_3=float(high[2]), upper_median=float(median(high)), upper_10=float(high[9]))


def samples(records, phase):
    # The last retry replaces all arms of its batch, including successful prefixes.
    last = {r["id"][0]: r["id"][1] for r in records}
    result = {}
    for record in records:
        index, retry, arm = record["id"]
        if retry != last[index] or index%2 == 0:
            continue
        require(0 < index < 24 and record["raw"]["code"] == 0, "invalid timed batch")
        for row in record["raw"]["data"]:
            case = row["case"]
            if case["workers"] != 7:
                continue
            key = case["variant"], arm, case["seed"]
            require(case["app"] == "intruder" and case["mode"] == "all"
                    and case["seed"] == FIRST[phase]+index//2 and key not in result,
                    "wrong or duplicate timed sample")
            latency = row["latency"]
            require("all" in latency and (phase != "request" or "request" in latency), "missing p99 metric")
            result[key] = latency
    return result


def references(root, phase):
    path = root/("requests.csv" if phase == "request" else "eligibility/comparisons.csv")
    result = {}
    with path.open(encoding="utf-8", newline="") as stream:
        for row in csv.DictReader(stream):
            if row["app"] != "intruder" or row["workers"] != "7":
                continue
            key = row["layout"], int(row["variant"]), row["left"], row["right"]
            require(row["n"] == "12" and key not in result, "wrong or duplicate comparison")
            result[key] = row
    return result


def phase_rows(directory, phase):
    root = directory/phase
    refs = references(root, phase)
    cases = ((1, "matched-ro", "split-ro"), (1, "split-ro", "pair-ro")) if phase == "isolate" else (
        (0, "ordered", "pair-ro"), (1, "ordered", "pair-ro"))
    metrics = ("all", "request") if phase == "request" else ("all",)
    seeds = range(FIRST[phase], FIRST[phase]+12)
    for layout in check.LAYOUTS:
        data = check.read(root/f"stamp-mutex/{layout}.json.gz")
        header = data["header"]
        require(header["suite"] == phase and header["layout"] == layout and header["blocks"] == 12
                and header["candidate"] == "pair-ro", "wrong STAMP run")
        values = samples(data["records"], phase)
        for variant, left, right in cases:
            ref = refs.get((layout, variant, left, right))
            require(ref and all((variant, arm, seed) in values for arm in (left, right) for seed in seeds),
                    "missing comparison or paired sample")
            for metric in metrics:
                pairs = [(values[variant, left, seed][metric]["p99"], values[variant, right, seed][metric]["p99"])
                         for seed in seeds]
                limits = bounds(pairs)
                # Match eligibility's float ratios and request.py's exact request ratios.
                ratio = (float(median(Fraction(b, a) for a, b in pairs)) if metric == "request"
                         else median(b/a for a, b in pairs))
                key = metric+"_p99" if phase == "request" else "p99"
                require(ratio == float(ref[key]), "different p99 ratio")
                yield dict(phase=phase, app="intruder", variant=variant, workers=7, layout=layout,
                           left=left, right=right, metric=metric, n=len(pairs), median=ratio, **limits)


def main(argv=None):
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--data", type=Path, default=check.DATA)
    cli.add_argument("--out", type=Path, help="write a new CSV instead of checking resolution.csv")
    args = cli.parse_args(argv)
    output = tables.csv_bytes([row for phase in FIRST for row in phase_rows(args.data, phase)])
    if args.out:
        with args.out.open("xb") as stream:
            stream.write(output)
    else:
        require(output == (args.data/"resolution.csv").read_bytes(), "different resolution.csv")


if __name__ == "__main__":
    main()
