"""Paired synchronous delegation measurements on the same SS-STM binary."""
import csv
import subprocess
import sys
from pathlib import Path

BINARY = Path(__file__).resolve().parents[2] / "target/release/examples/polymer_large"


def run(size, threads, seed, mode):
    output = subprocess.check_output(
        [BINARY, str(size), str(threads), str(seed), mode], text=True, timeout=90
    )
    row, = csv.DictReader(output.splitlines())
    d = {k: int(v) for k, v in row.items()}
    if ((d["sites"], d["threads"], d["seed"]) != (size, threads, seed)
            or d["requests"] != 4_000_000 or d["formed"] - d["broken"] != d["bonds"]
            or d["formed"] + d["broken"] + d["limits"] > d["requests"]):
        raise ValueError(row)
    return d


def main():
    writer = None
    for size in (257, 4096, 65536, 2):
        workers = [16] if size == 2 else [1, 2, 4, 8, 16]
        for i in range(5):
            for threads in workers[i:] + workers[:i]:
                modes = ["scale", "delegated"]
                if i % 2:
                    modes.reverse()
                rows = {mode: run(size, threads, i + 1, mode) for mode in modes}
                if threads == 1:
                    for key in ("formed", "broken", "limits", "bonds"):
                        if rows["scale"][key] != rows["delegated"][key]:
                            raise ValueError(rows)
                for mode, row in rows.items():
                    if writer is None:
                        writer = csv.DictWriter(sys.stdout, ["mode", *rows["delegated"]])
                        writer.writeheader()
                    writer.writerow(dict(mode=mode, **row))
                sys.stdout.flush()


if __name__ == "__main__":
    main()
