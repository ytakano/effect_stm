"""Pair contended retry costs and call rates with success fractions from p99 runs."""
from fractions import Fraction
import gzip
from itertools import combinations
from statistics import median
import sys

from ..records import decode, require
from . import bundle, design, tables, view


def verified_runs(directory, study):
    data, _ = view.verified_data(directory, study)
    for layout in design.LAYOUTS:
        yield decode(gzip.decompress(data[f"{layout}-contend.json.gz"]))


def metrics(samples, arm):
    # tables.validate requires positive success, calls, elapsed time and attempts.
    normal = samples[arm, "none"]
    return {
        "attempts_per_success": [Fraction(s["attempts"], s["success"]) for s in normal],
        "calls_per_second": [Fraction(s["calls"] * 10**9, s["elapsed_ns"]) for s in normal],
        "all_success": [Fraction(s["success"], s["calls"]) for s in samples[arm, "all"]],
    }


def summarize(info):
    require(info["stage"] == "contend" and "contend" in bundle.timing_stages(info["study"])
            and info["blocks"] == 12, "expected a 12-block contention run")
    tables.validate(info)
    rows = []
    for base, samples in tables._conditions(info):
        values = {arm: metrics(samples, arm) for arm in design.ARMS[info["study"]]}
        for left, right in combinations(values, 2):
            row = dict(base, left=left, right=right, n=info["blocks"])
            for name, a in values[left].items():
                b = values[right][name]
                row[name + "_left"] = float(median(a))
                row[name + "_right"] = float(median(b))
                pairs = zip(a, b, strict=True)
                if name == "all_success":
                    row[name + "_delta"] = float(median(y - x for x, y in pairs))
                else:
                    row[name + "_ratio"] = float(median(y / x for x, y in pairs))
            costs = zip(values[left]["attempts_per_success"], values[right]["attempts_per_success"], strict=True)
            row["attempts_per_success_higher"] = sum(y > x for x, y in costs)
            rows.append(row)
    return rows


def main():
    rows = []
    for study in design.ARMS:
        if "contend" in bundle.timing_stages(study):
            for info in verified_runs(view.HERE / "data" / study, study):
                rows.extend(summarize(info))
    sys.stdout.buffer.write(tables.csv_bytes(rows))


if __name__ == "__main__":
    main()
