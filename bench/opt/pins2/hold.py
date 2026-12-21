"""Alternate the two isolated probes and retain each repetition."""

import argparse
import csv
import statistics
import subprocess
from collections import defaultdict
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("probes", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--cpu", type=int, required=True)
    args = parser.parse_args()
    args.out.mkdir()
    for name in ("base", "pins"):
        subprocess.run(["sha256sum", "-c", "probe.sha256"], cwd=args.probes / name, check=True)
    rows = defaultdict(list)
    for i in range(12):
        order = ("base", "pins") if i % 2 == 0 else ("pins", "base")
        for name in order:
            exe = args.probes / name / "target/release/examples/pins_probe"
            report = subprocess.check_output(["taskset", "-c", str(args.cpu), exe, "hold"], text=True)
            (args.out / f"{i:02}-{name}.csv").write_text(report)
            seen = set()
            for row in csv.DictReader(report.splitlines()):
                key = (name, row["backend"], row["w"], row["busy"])
                if key in seen:
                    raise ValueError("duplicate probe row")
                seen.add(key)
                rows[key].append(tuple(int(row[k]) for k in ("p50_ns", "p95_ns", "max_ns")))
            if len(seen) != 9:
                raise ValueError("missing probe row")
    with (args.out / "summary.csv").open("w", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(["build", "backend", "w", "busy", "median_p50_ns", "median_p95_ns", "max_ns"])
        for key, records in sorted(rows.items()):
            if len(records) != 12:
                raise ValueError("missing repetition")
            p50, p95, peaks = zip(*records)
            writer.writerow([*key, statistics.median(p50), statistics.median(p95), max(peaks)])


if __name__ == "__main__":
    main()
