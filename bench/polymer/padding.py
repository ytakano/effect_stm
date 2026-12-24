"""Measure SS-STM placement at fixed logical workload."""
import csv
import random
import sys

from profile import BINARY, REQUESTS, run

BIN = BINARY.parents[2] / "polymer-padding"
LAYOUTS = ("8", "16", "32", "64", "128", "64-shift")
MODES = ("local", "striped", "local_read", "striped_read", "global", "read")
SIZES = (65536, 1_000_000)
SEEDS = range(1, 6)
THREADS = 16


def measure():
    writer = None
    for seed in SEEDS:
        cases = [(n, layout, mode) for n in SIZES for layout in LAYOUTS for mode in MODES]
        random.Random(seed).shuffle(cases)
        for size, layout, mode in cases:
            row = run(size, THREADS, seed, mode, BIN / layout)
            row.update(layout=layout, requests=REQUESTS)
            if writer is None:
                writer = csv.DictWriter(sys.stdout, list(row), lineterminator="\n")
                writer.writeheader()
            writer.writerow(row)
            sys.stdout.flush()


if __name__ == "__main__":
    measure()
