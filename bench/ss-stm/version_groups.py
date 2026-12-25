"""Validate and summarize a full single-worker ss_version_groups CSV."""

import argparse
import csv
import sys
from fractions import Fraction
from statistics import median

HEADER = "program,seed,pass,position,backend,requests,elapsed_ns,checksum,db_mod4096,cx_mod4096"
PROGRAMS = ("record", "correct", "signal_at")
METHODS = ("ss", "identity", "inferred")
SEEDS = range(1, 7)


def read_times(source):
    rows = csv.reader(source, strict=True)
    if next(rows, None) != HEADER.split(","):
        raise ValueError("unexpected header")
    times = {}
    programs, methods = PROGRAMS, METHODS
    for seed in SEEDS:
        if seed == 4:
            methods = methods[::-1]
        for program in programs:
            checksum = None
            for run, order in enumerate((methods, methods[::-1]), 1):
                for pos, method in enumerate(order, 1):
                    row = next(rows, [])
                    expected = [program, str(seed), str(run), str(pos), method, "4000000"]
                    if len(row) != 10 or row[:6] != expected:
                        raise ValueError(f"expected {expected} after {len(times)} results")
                    if not all(s.isascii() and s.isdecimal() for s in row[6:]):
                        raise ValueError(f"invalid integer on line {rows.line_num}")
                    ns, reply, db, cx = map(int, row[6:])
                    # Rust Duration stores u64 seconds and a subsecond remainder.
                    if not 0 < ns < (1 << 64) * 10**9 or max(db, cx) >= 4096:
                        raise ValueError(f"invalid duration or address on line {rows.line_num}")
                    if reply >= 1 << 64 or checksum is not None and reply != checksum:
                        raise ValueError(f"invalid checksum on line {rows.line_num}")
                    checksum = reply
                    times[program, seed, method, run] = ns
        methods = methods[1:] + methods[:1]
        programs = programs[1:] + programs[:1]
    if next(rows, None) is not None:
        raise ValueError("extra rows")
    return times


def decision(ratio, target_aa, control_aa):
    if max(target_aa, control_aa) <= Fraction(1, 50):
        if ratio >= Fraction(21, 20):
            return "faster"
        if ratio <= Fraction(20, 21):
            return "slower"
    return "undecided"


def summarize(times):
    for program in PROGRAMS:
        aa, totals = {}, {}
        for method in METHODS:
            deviations = []
            for seed in SEEDS:
                first, second = (times[program, seed, method, i] for i in (1, 2))
                deviations.append(abs(Fraction(first, second) - 1))
                totals[method, seed] = first + second
            aa[method] = median(deviations)
        for control in ("identity", "ss"):
            ratio = median(Fraction(totals[control, seed], totals["inferred", seed])
                           for seed in SEEDS)
            verdict = decision(ratio, aa["inferred"], aa[control])
            yield program, control, aa["inferred"], aa[control], ratio, verdict


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv_path")
    args = parser.parse_args()
    try:
        with open(args.csv_path, encoding="utf-8", newline="") as source:
            times = read_times(source)
    except (OSError, ValueError, csv.Error) as error:
        parser.error(str(error))
    out = csv.writer(sys.stdout, lineterminator="\n")
    out.writerow(("program", "control", "inferred_aa", "control_aa", "inferred_rate_ratio", "decision"))
    for program, control, target_aa, control_aa, ratio, verdict in summarize(times):
        out.writerow((program, control, float(target_aa), float(control_aa), float(ratio), verdict))
