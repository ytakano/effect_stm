"""Check a complete k3_vacation run, then summarize paired repetitions."""
import argparse
import csv
from itertools import product
from pathlib import Path
from statistics import median
import sys

MODES = ("direct", "customer", "car", "tracked-car", "conflict", "norec-customer")
MULTI_MODES = tuple("multi" if m == "tracked-car" else m for m in MODES)
CELL_MODES = ("tracked-direct", "multi", "cell-direct", "cell-multi", "cell-conflict", "norec-customer")
WORKERS = (1, 4, 8, 16)
SPANS = (922, 10, 1)
REQUESTS = 4096 * 17
ROUNDS = range(1, 13)


def load(source, modes=MODES):
    runs = {}
    for row in csv.DictReader(source):
        key = (int(row["round"]), int(row["workers"]), int(row["span"]), row["name"])
        ns, conflicts, grouped = (int(row[k]) for k in ("ns", "conflicts", "grouped"))
        if key in runs or int(row["requests"]) != REQUESTS or ns <= 0:
            raise ValueError(f"duplicate or invalid run: {key}")
        if not 0 <= grouped <= min(REQUESTS, conflicts):
            raise ValueError(f"inconsistent group count: {key}")
        if (key[1] == 1 and conflicts) or (key[3] in ("direct", "tracked-direct", "cell-direct") and grouped):
            raise ValueError(f"unexpected conflicts or delegation: {key}")
        reissues = int(row["reissues"])
        if not 0 <= conflicts - 16 * reissues <= 15 * REQUESTS or reissues < 0:
            raise ValueError(f"inconsistent retry count: {key}")
        runs[key] = ns, conflicts, grouped, reissues
    if runs.keys() != set(product(range(13), WORKERS, SPANS, modes)):
        raise ValueError("missing or unexpected runs")
    return runs


def summarize(launches, out, multi=False, cell=False):
    target = "cell-multi" if cell else "multi" if multi else "conflict"
    modes = CELL_MODES if cell else MULTI_MODES if multi else MODES
    label = target.replace("-", "_")
    out.writerow(["span", "workers", "mode", "million_per_second", "conflicts_per_request",
                  "grouped_pct", "reissues_per_request", f"paired_{label}_over_mode", f"{label}_wins", "pairs"])
    for span, workers, mode in product(SPANS, WORKERS, modes):
        pairs = [(runs[r, workers, span, mode], runs[r, workers, span, target])
                 for runs in launches for r in ROUNDS]
        rows = [row for row, _ in pairs]
        ratios = [row[0] / candidate[0] for row, candidate in pairs]
        values = [median(REQUESTS * 1000 / ns for ns, _, _, _ in rows),
                  median(c / REQUESTS for _, c, _, _ in rows),
                  median(g * 100 / REQUESTS for _, _, g, _ in rows),
                  median(row[3] / REQUESTS for row in rows), median(ratios)]
        out.writerow([span, workers, mode, *(round(v, 5) for v in values),
                      sum(x > 1 for x in ratios) if mode != target else "NA", len(pairs)])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    experiment = parser.add_mutually_exclusive_group()
    experiment.add_argument("--multi-key", action="store_true")
    experiment.add_argument("--multi-cell", action="store_true")
    parser.add_argument("files", nargs="+")
    args = parser.parse_args()
    if len({Path(path).resolve() for path in args.files}) != len(args.files):
        sys.exit("Pass distinct run files, one per launch.")
    modes = CELL_MODES if args.multi_cell else MULTI_MODES if args.multi_key else MODES
    launches = []
    for path in args.files:
        with open(path, newline="") as source:
            launches.append(load(source, modes))
    summarize(launches, csv.writer(sys.stdout, lineterminator="\n"), args.multi_key, args.multi_cell)
