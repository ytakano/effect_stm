"""Run the order-preserving polymer sweep or summarize a complete CSV."""
import csv
import random
import subprocess
import sys
from collections import defaultdict
from pathlib import Path
from statistics import median

BINARY = Path(__file__).resolve().parents[2] / "target/release/examples/polymer_schedule"
MODES = ("global", "static", "aligned", "distributed")
SIZES = (65536, 1_000_000)
THREADS = (1, 2, 4, 8, 16)
SEEDS = range(1, 6)
REQUESTS = 4_000_000
CASES = [("serial", 1)] + [(m, t) for t in THREADS for m in MODES]


def measure():
    writer = None
    for seed in SEEDS:
        order = [(n, m, t) for n in SIZES for m, t in CASES]
        random.Random(seed).shuffle(order)
        for n, mode, threads in order:
            cmd = [BINARY, str(n), str(threads), str(seed), mode]
            output = subprocess.check_output(cmd, timeout=120, text=True)
            row, = csv.DictReader(output.splitlines())
            if (int(row["sites"]), int(row["threads"]), int(row["seed"]), row["mode"]) != (
                n, threads, seed, mode
            ):
                raise ValueError(row)
            if writer is None:
                writer = csv.DictWriter(sys.stdout, list(row), lineterminator="\n")
                writer.writeheader()
            writer.writerow(row)
            sys.stdout.flush()


def summarize(stream, output):
    groups = defaultdict(dict)
    expected = {}
    for row in csv.DictReader(stream):
        mode = row.pop("mode")
        d = {k: int(v) for k, v in row.items()}
        n, threads, seed = d["sites"], d["threads"], d["seed"]
        group = groups[n, mode, threads]
        if (n not in SIZES or (mode, threads) not in CASES or seed not in SEEDS
                or seed in group or d["requests"] != REQUESTS or min(d.values()) < 0):
            raise ValueError(d)
        counts = d["formed"], d["broken"]
        if (counts != expected.setdefault((n, seed), counts)
                or not 0 <= counts[0] - counts[1] < n or sum(counts) > REQUESTS):
            raise ValueError(f"Result mismatch: {row}")
        total = d["total_ns"]
        if (d["execute_ns"] <= 0 or total != d["schedule_ns"] + d["execute_ns"]
                or d["resubmits"] > 1024 * REQUESTS
                or not 0 <= d["conflicts"] - 3 * d["resubmits"] <= 2 * REQUESTS
                or (threads == 1 and (d["conflicts"] or d["resubmits"]))):
            raise ValueError(d)
        group[seed] = (total / 1e6, d["schedule_ns"] / 1e6, d["execute_ns"] / 1e6,
                       100 * d["schedule_ns"] / total, REQUESTS * 1000 / total,
                       sum(counts) * 1000 / total, d["conflicts"], d["resubmits"])
    writer = csv.writer(output, lineterminator="\n")
    writer.writerow(["sites", "mode", "threads", "total_ms", "schedule_ms", "execute_ms",
                     "schedule_pct", "Mreq_s", "Mchanges_s", "conflicts", "resubmits",
                     "speedup_vs_serial", "min_total_ms", "max_total_ms"])
    for n in SIZES:
        for mode, threads in CASES:
            group = groups[n, mode, threads]
            if set(group) != set(SEEDS):
                raise ValueError(f"Incomplete group: {n} {mode} {threads}")
            cols = list(zip(*group.values()))
            baseline = median(r[0] for r in groups[n, "serial", 1].values())
            writer.writerow([n, mode, threads, *map(median, cols), baseline / median(cols[0]),
                             min(cols[0]), max(cols[0])])


if __name__ == "__main__":
    if sys.argv[1:] == ["measure"]:
        measure()
    elif sys.argv[1:] == ["summary"]:
        summarize(sys.stdin, sys.stdout)
    else:
        sys.exit("usage: schedule.py measure|summary")
