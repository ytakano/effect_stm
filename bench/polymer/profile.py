"""Run the direct SS-STM placement controls. No KaSim or delegation."""
import csv
import random
import subprocess
import sys
from pathlib import Path

BINARY = Path(__file__).resolve().parents[2] / "target/release/examples/polymer_profile"
MODES = ("global", "block", "local", "striped", "read", "fixed", "local_read", "striped_read")
REQUESTS = 4_000_000


def run(size, threads, seed, mode, binary=BINARY):
    cmd = [binary, str(size), str(threads), str(seed), mode]
    row, = csv.DictReader(subprocess.check_output(cmd, text=True, timeout=60).splitlines())
    if (int(row["sites"]), int(row["threads"]), int(row["seed"]), row["mode"]) != (
        size, threads, seed, mode
    ):
        raise ValueError(row)
    if (mode != "global" or threads == 1) and (int(row["limits"]) or int(row["conflicts"])):
        raise ValueError(row)
    if mode.endswith("read") and int(row["changes"]):
        raise ValueError(row)
    return row


def main():
    writer = None
    for seed in range(1, 6):
        cases = [(n, t) for n in (65536, 1_000_000) for t in (1, 2, 4, 8, 16)]
        rng = random.Random(seed)
        rng.shuffle(cases)
        for size, threads in cases:
            modes = list(MODES)
            rng.shuffle(modes)
            rows = {m: run(size, threads, seed, m) for m in modes}
            for k in ("changes", "bonds"):
                if rows["local"][k] != rows["striped"][k]:
                    raise ValueError(rows)
            for row in rows.values():
                row["requests"] = REQUESTS
                if writer is None:
                    writer = csv.DictWriter(sys.stdout, list(row), lineterminator="\n")
                    writer.writeheader()
                writer.writerow(row)
            sys.stdout.flush()


if __name__ == "__main__":
    main()
