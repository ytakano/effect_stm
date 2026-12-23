"""Compare medians of separate rapid measurements. Never launch workloads."""
import csv
from collections import defaultdict
from itertools import product
from math import isfinite
from pathlib import Path
from statistics import median
import sys

ROOT = Path(__file__).resolve().parent
WORKERS = (1, 4, 8, 16)
OLD = "double-k3 double ss norec-k3 norec tl2 fast-stm stm mutex".split()
NEW = "cell-multi"
CASES = {
    "intruder": ("mixed", ("true", "false")),
    "labyrinth": ("mode", ("straight", "sparse", "dense")),
    "vacation": ("span", ("922", "10", "1")),
}


def read_launch(rows, app, names, sequential):
    field, cases = CASES[app]
    runs = {}
    for r in rows:
        i, w, case, name = key = int(r["round"]), int(r["workers"]), r[field], r["name"]
        ms = float(r["ms"])
        if key in runs or not isfinite(ms) or ms <= 0:
            raise ValueError(f"duplicate or invalid time at {key}")
        if app == "labyrinth":
            count = int(r["requests"])
            routed, failed, capped, length, reroutes = (
                int(r[k]) for k in ("routed", "no_path", "capped", "length", "reroutes"))
            if (count != (1024 if case == "sparse" else 2560)
                    or min(routed, failed, capped, reroutes) < 0
                    or routed + failed + capped != count or not 8 * routed <= length <= 16 * routed
                    or (case == "straight" and routed != count)):
                raise ValueError(f"invalid routing at {key}")
            result = routed, failed, capped, length
            if w == 1 and sequential.setdefault((i, case), result) != result:
                raise ValueError(f"sequential routing mismatch at {key}")
            rate = count / ms / 1000
            completed = routed / ms / 1000
            calls = routed + reroutes
        else:
            count = 131072 if app == "intruder" else 69632
            calls = 2 * count if case == "true" else count
            rate = float(r["mpps" if app == "intruder" else "mrps"])
            if not isfinite(rate) or rate <= 0 or abs(rate * ms - count / 1000) > 0.001:
                raise ValueError(f"invalid throughput at {key}")
            completed = rate
        grouped = int(r["grouped"])
        if not 0 <= grouped <= calls or (w == 1 and grouped):
            raise ValueError(f"invalid grouping at {key}")
        runs[key] = rate, completed
    if runs.keys() != set(product(range(10), WORKERS, cases, names)):
        raise ValueError(f"incomplete or unexpected runs for {app}")
    return runs


def measurements(app):
    samples = defaultdict(list)
    sequential = {}
    for folder, names in [("archive", OLD), ("new", [NEW])]:
        if app == "vacation" and folder == "new":
            continue
        for suffix in ("1", "2", "3") if app == "labyrinth" else ("",):
            with (ROOT / folder / f"{app}{suffix}.csv").open(newline="") as src:
                runs = read_launch(csv.DictReader(src), app, names, sequential)
            for (i, w, case, name), pair in runs.items():
                if i != 0:
                    samples[case, w, name].append(pair)
    rates = {key: tuple(map(median, zip(*pairs))) for key, pairs in samples.items()}
    if app == "vacation":
        with (ROOT.parent / "vacation/cell/summary.csv").open(newline="") as src:
            for row in csv.DictReader(src):
                if row["mode"] != NEW:
                    continue
                key = row["span"], int(row["workers"]), NEW
                rate = float(row["million_per_second"])
                if key in rates or int(row["pairs"]) != 36 or not isfinite(rate) or rate <= 0:
                    raise ValueError(f"invalid Vacation result for {key}")
                rates[key] = rate, rate
    if rates.keys() != set(product(CASES[app][1], WORKERS, [NEW, *OLD])):
        raise ValueError(f"missing or extra conditions for {app}")
    return rates


def compare(out):
    writer = csv.writer(out, lineterminator="\n")
    writer.writerow(["app", "case", "workers", "million_per_second", NEW, *OLD,
                     "vs_double_k3", "best_other_stm", "vs_best_other_stm", "vs_mutex"])
    for app, (_, cases) in CASES.items():
        rates = measurements(app)
        units = {"intruder": ["packets"], "vacation": ["requests"],
                 "labyrinth": ["requests", "routes"]}[app]
        for case, w in product(cases, WORKERS):
            for col, unit in enumerate(units):
                values = {name: rates[case, w, name][col] for name in [NEW, *OLD]}
                fastest = max((key for key in OLD if key != "mutex"), key=values.get)
                writer.writerow([app, case, w, unit, *(f"{x:.5f}" for x in values.values()),
                                 f"{values[NEW] / values['double-k3']:.4f}", fastest,
                                 f"{values[NEW] / values[fastest]:.4f}",
                                 f"{values[NEW] / values['mutex']:.4f}"])


if __name__ == "__main__":
    compare(sys.stdout)
