"""Summarize the placement experiment (read CSV on stdin)."""
import csv
import sys
from collections import defaultdict
from statistics import median


def main():
    groups = defaultdict(list)
    for row in csv.DictReader(sys.stdin):
        n, threads, seed, requests, changes, elapsed, conflicts, limits, total, spread, shortest, longest = (
            int(row[k]) for k in (
                "sites", "threads", "seed", "requests", "changes", "elapsed_ns",
                "conflicts", "limits", "sum_worker_ns", "start_spread_ns",
                "min_worker_ns", "max_worker_ns",
            )
        )
        groups[n, row["mode"], threads].append((
            seed, requests * 1000 / elapsed, changes * 1000 / elapsed, elapsed / 1e6,
            conflicts, limits, total / requests, total / (threads * elapsed),
            spread / 1000, shortest / 1e6, longest / 1e6,
        ))
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["sites", "mode", "threads", "Mreq_s", "Mchanges_s", "elapsed_ms",
                     "conflicts", "limits", "worker_ns_per_req", "mean_worker_to_elapsed",
                     "start_spread_us", "min_worker_ms", "max_worker_ms", "request_speedup"])
    for (n, mode, threads), runs in sorted(groups.items()):
        if sorted(r[0] for r in runs) != [1, 2, 3, 4, 5]:
            raise ValueError((n, mode, threads))
        values = [median(x) for x in list(zip(*runs))[1:]]
        baseline = median(r[1] for r in groups[n, mode, 1])
        writer.writerow([n, mode, threads, *values, values[0] / baseline])


if __name__ == "__main__":
    main()
