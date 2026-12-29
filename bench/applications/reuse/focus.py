"""Post-hoc decomposition of the three two-second STAMP comparisons."""
import argparse
import csv
from fractions import Fraction
from math import isfinite
from pathlib import Path
import re
from statistics import median
import sys

DATA = Path(__file__).resolve().parent / "data/single/focus"
CASES = (("labyrinth", "1"), ("vacation", "0"), ("vacation", "1"))
GROUPS = [(*case, name) for case in CASES for name in ("ordered-aa", "matched")]
FIELDS = ("app", "input", "comparison", "pairs", "reset_low", "reset_high", "reset_low_wins",
          "round_speed", "round_low", "round_high", "round_wins", "left_reset_fraction", "right_reset_fraction")


def index(directory, name):
    records = {}
    with (directory / f"{name}.csv").open(newline="") as stream:
        rows = csv.DictReader(stream, strict=True)
        if not rows.fieldnames or len(set(rows.fieldnames)) != len(rows.fieldnames):
            raise ValueError(f"invalid header in {name}")
        for row in rows:
            comparison = row["comparison"]
            labels = dict(block="focus-" + comparison, stage="matrix-stamp", suite="stamp", method="ss",
                          workers="7", pairs="12", left="ordered",
                          right="matched" if comparison == "matched" else "ordered")
            key = row["app"], row["input"], comparison
            if name != "medians":
                key = (*key, row["pair"])
            if (key in records or None in row or None in row.values()
                    or any(row[k] != v for k, v in labels.items())):
                raise ValueError(f"invalid or duplicate {name} row: {key}")
            records[key] = row
    expected = set(GROUPS) if name == "medians" else {(*g, str(i)) for g in GROUPS for i in range(1, 13)}
    if records.keys() != expected:
        raise ValueError(f"incomplete or foreign {name} rows")
    return records


def durations(row, side):
    count, work, reset, elapsed = (int(row[f"{side}_{k}"]) for k in
                                   ("rounds", "round_ns", "reset_ns", "elapsed_ns"))
    if (count <= 1 or min(work, reset) <= 0 or work + reset > elapsed
            or not 150_000_000 < elapsed <= 2_000_000_000
            or reset / elapsed != float(row[side + "_reset_fraction"])):
        raise ValueError(f"invalid {side} coordinator times")
    # Worker 0 checkpoints a completed round before counting its whole reset.
    # The saved prefix therefore contains either count-1 or count resets.
    return Fraction(work, count), Fraction(reset, count), Fraction(reset, count - 1), Fraction(reset, elapsed)


def observation(row):
    left, left_min, left_max, lf = durations(row, "left")
    right, right_min, right_max, rf = durations(row, "right")
    speed = left / right
    if float(speed) != float(row["round_speed"]):
        raise ValueError("wrong round speed")
    return left_min / right_max, left_max / right_min, speed, lf, rf


def summarize(rows):
    low, high, speed, left, right = zip(*rows, strict=True)
    if len(speed) != 12:
        raise ValueError("expected twelve pairs")
    ordered = sorted(speed)
    return (float(median(low)), float(median(high)), sum(x > 1 for x in low),
            float(median(speed)), float(ordered[2]), float(ordered[9]), sum(x > 1 for x in speed),
            float(median(left)), float(median(right)))


def report(directory):
    pairs, medians, timing = (index(directory, name) for name in ("pairs", "medians", "timing"))
    results, inputs = [], {}
    for group in GROUPS:
        observations, rates = [], []
        for i in range(1, 13):
            key = (*group, str(i))
            pair, row = pairs[key], timing[key]
            order = ("left", "right") if i % 2 else ("right", "left")
            digest = pair["input_sha256"]
            source = group[:2], i if group[0] == "vacation" else None
            a, b = float(pair["left_rate"]), float(pair["right_rate"])
            if ((pair["first"], pair["p99_first"]) != order or row["first"] != order[0]
                    or not re.fullmatch("[0-9a-f]{64}", digest) or inputs.setdefault(source, digest) != digest
                    or row["input_sha256"] != digest or not all(0 < x and isfinite(x) for x in (a, b))
                    or not b / a == float(pair["speed"]) == float(row["speed"])):
                raise ValueError(f"inconsistent pair: {key}")
            observations.append(observation(row))
            rates.append(b / a)
        if median(rates) != float(medians[group]["speed"]):
            raise ValueError(f"wrong throughput median: {group}")
        results.append((*group, 12, *summarize(observations)))
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, nargs="?", default=DATA)
    rows = report(parser.parse_args().directory)
    csv.writer(sys.stdout, lineterminator="\n").writerows([FIELDS, *rows])
