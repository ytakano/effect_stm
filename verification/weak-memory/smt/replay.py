"""Replay the saved SMT-LIB in a new Z3 process for each configuration."""

import argparse
import csv
from itertools import groupby
from pathlib import Path
import subprocess


def replay(directory, z3):
    timing = directory / "replay.tsv"
    with (directory / "summary.csv").open() as log, timing.open("x") as report:
        rows = csv.DictReader(log)
        for name, cases in groupby(rows, key=lambda r: r["group"]):
            expected = []
            inputs = []
            for case in cases:
                if case["expected"] != case["actual"] or case["actual"] not in ("sat", "unsat"):
                    raise ValueError(case)
                expected.append(case["actual"])
                inputs.append((directory / name / (case["case"] + ".smt2")).read_text())
            result = subprocess.run(
                ["/usr/bin/time", "-f", name + "\t%e\t%M\t%x", z3, "-in", "-t:30000"],
                text=True, input="\n(reset)\n".join(inputs), stderr=report,
                stdout=subprocess.PIPE, check=True,
            )
            if result.stdout.splitlines() != expected:
                raise ValueError(f"{name}: replay mismatch: {result.stdout}")
            print(name, len(expected))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("z3", type=Path)
    args = parser.parse_args()
    replay(args.directory, args.z3)
