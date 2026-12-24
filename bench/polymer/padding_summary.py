"""Check the complete sweep and summarize per-run rates."""
import csv
import sys
from collections import defaultdict
from statistics import median

from padding import LAYOUTS, MODES, REQUESTS, SEEDS, SIZES, THREADS


def summarize():
    groups = defaultdict(dict)
    matched = {}
    for r in csv.DictReader(sys.stdin):
        n, layout, mode, seed = int(r["sites"]), r["layout"], r["mode"], int(r["seed"])
        key = n, layout, mode
        if (n not in SIZES or layout not in LAYOUTS or mode not in MODES
                or int(r["threads"]) != THREADS or int(r["requests"]) != REQUESTS
                or seed not in SEEDS or seed in groups[key]):
            raise ValueError(r)
        changes, bonds, conflicts, limits, elapsed = (
            int(r[k]) for k in ("changes", "bonds", "conflicts", "limits", "elapsed_ns")
        )
        if (mode != "global" and (conflicts or limits)) or (mode.endswith("read") and changes):
            raise ValueError(r)
        if mode in ("local", "striped"):
            pair = changes, bonds
            if matched.setdefault((n, seed), pair) != pair:
                raise ValueError(f"Different logical results: {r}")
        groups[key][seed] = (REQUESTS * 1000 / elapsed, changes * 1000 / elapsed,
                             conflicts, limits, elapsed / 1e6)
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["sites", "layout", "mode", "median_Mreq_s", "median_Mchanges_s",
                     "median_conflicts", "median_limits", "median_ms", "min_Mreq_s", "max_Mreq_s"])
    for n in SIZES:
        for layout in LAYOUTS:
            for mode in MODES:
                rows = groups[n, layout, mode]
                if set(rows) != set(SEEDS):
                    raise ValueError(f"Incomplete group: {n} {layout} {mode}")
                columns = list(zip(*rows.values()))
                writer.writerow([n, layout, mode, *map(median, columns),
                                 min(columns[0]), max(columns[0])])


if __name__ == "__main__":
    summarize()
