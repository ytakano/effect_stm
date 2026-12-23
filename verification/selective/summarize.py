"""Check three SW10 measure.py CSVs and write one row per configuration.

Usage: python3 verification/selective/summarize.py base.csv broadcast.csv selective.csv

All inputs must contain the same consecutive repeats from 1 (one is fine).
Supply --repeats N to detect a missing final repeat in all three files.
Elapsed time, rates, batch means and each p50/p95/p99 are separate medians
across repeats. Quantiles summarize per-run quantiles, without pooling samples.
Counts, sample sizes, sizes in bytes and ratios retain their per-run values.
"""

import argparse
import csv
import math
import re
import sys
from contextlib import ExitStack
from decimal import Decimal, localcontext
from pathlib import Path
from statistics import median

MODES = ("base", "broadcast", "selective")
CASES = {"same": 0, "independent": 1, "stride64": 64, "collision": 256, "tight": 1}
COSTS = ("clock", "register", "release", "poll", "cancel")
PAIRS = ["register_release_mean_ns", "bind_poll_cancel_mean_ns"]
SIZES = ["inline_bytes", "heap_bytes", "context_bytes", "future_bytes"]


def quantiles(name):
    return [f"{name}_p{p}_ns" for p in (50, 95, 99)]


SETUP = [key for name in COSTS for key in quantiles(name)] + PAIRS
MEDIANS = ["elapsed_ns", "updates_s", "successes_s"] + SETUP + quantiles("latency")
FIELDS = (
    "mode source binary_sha256 cpu repeat rounds q h case readers limit elapsed_ns updates "
    "reader_successes limit_hits successes wakes resubmissions latency_samples updates_s "
    "successes_s wakes_per_success resubmissions_per_success wakes_per_reader_success "
    "resubmissions_per_reader_success limit_hit_rate"
).split() + SIZES + SETUP + quantiles("latency")


def check(ok, why):
    if not ok:
        raise ValueError(why)


def number(s):
    check(re.fullmatch(r"0|[1-9][0-9]{0,38}", s), f"expected unsigned integer, got {s!r}")
    return int(s)


def configurations(mode):
    yield 0, 0, "disabled", 0
    for q in ([8] if mode == "base" else [8, 64, 256, 1024]):
        for h in ([0, 64, 256] if mode == "selective" else [0]):
            yield q, h, "zero", 0
            for k in ([8] if q == 8 else [8, 64]):
                for case in CASES:
                    yield q, h, case, k


def verify(row, key, n):
    q, h, case, k = key
    elapsed = number(row["elapsed_ns"])
    check(elapsed > 0, "zero elapsed time")
    # Half the readers make one extra attempt on an early notification.
    # With the tight limit they exit at that point and miss the second wake.
    slot = CASES.get(case, 0)
    calls = n * k
    early = calls // 2 if slot and (h == 0 or slot % h == 0) else 0
    hits = early if case == "tight" else 0
    ok = calls - hits
    successes = 2 * n + ok
    wakes = calls + early - hits
    resub = calls + wakes
    expected = dict(
        limit=2 if case == "tight" else (3 if k else 0), updates=2 * n,
        reader_successes=ok, limit_hits=hits, successes=successes, wakes=wakes,
        resubmissions=resub, latency_samples=n if k else 0,
        updates_s=round(2 * n * 1e9 / elapsed, 3), successes_s=round(successes * 1e9 / elapsed, 3),
        wakes_per_success=wakes / successes, resubmissions_per_success=resub / successes,
        wakes_per_reader_success=wakes / ok if k else "",
        resubmissions_per_reader_success=resub / ok if k else "",
        limit_hit_rate=hits / calls if k else "",
    )
    for name, value in expected.items():
        check(row[name] == str(value), f"unexpected {name}, expected {value!r}")

    check(number(row["inline_bytes"]) and number(row["context_bytes"]), "empty store or context")
    check((number(row["heap_bytes"]) == 0) == (not q or row["mode"] == "base"), "wrong heap size")
    if q:
        check(number(row["future_bytes"]), "empty future")
        for field in PAIRS:
            mean = float(row[field])
            check(math.isfinite(mean * n) and mean > 0 and str(round(mean * n) / n) == row[field],
                  f"invalid {field}")
    else:
        check(not any(row[f] for f in SETUP + ["future_bytes"]), "unexpected setup data")
    if not k:
        check(not any(row[f] for f in quantiles("latency")), "unexpected latency")
    for name in (COSTS if q else ()) + (("latency",) if k else ()):
        p50, p95, p99 = (number(row[f]) for f in quantiles(name))
        check(p50 <= p95 <= p99, f"unordered {name} quantiles")


def read(file, mode):
    reader = csv.reader(file, strict=True)
    check(next(reader, []) == FIELDS, "unexpected CSV header")
    groups = {key: {} for key in configurations(mode)}
    setup = {}
    identity = None
    try:
        for values in reader:
            row = dict(zip(FIELDS, values, strict=True))
            check(row["mode"] == mode, f"expected mode {mode}")
            info = row["source"], row["binary_sha256"], row["cpu"], number(row["rounds"])
            if identity is None:
                source, digest, cpu, rounds = identity = info
                check(Path(source).is_absolute() or re.fullmatch(r"[0-9a-f]{40}(?:[0-9a-f]{24})?", source),
                      "invalid source")
                check(re.fullmatch(r"[0-9a-f]{64}", digest), "invalid binary hash")
                if cpu:
                    number(cpu)
                check(1 <= rounds <= 100_000, "invalid round count")
            check(info == identity, "source, binary, CPU or rounds changed")
            repeat = number(row["repeat"])
            q, h = number(row["q"]), number(row["h"])
            key = q, h, row["case"], number(row["readers"])
            check(key in groups, f"unexpected configuration {key}")
            check(repeat not in groups[key], f"duplicate {key} in repeat {repeat}")
            verify(row, key, rounds)
            shared = [row[f] for f in SIZES + SETUP]
            check(setup.setdefault((repeat, q, h), shared) == shared, "inconsistent shared measurements")
            groups[key][repeat] = row
    except ValueError as error:
        raise ValueError(f"line {reader.line_num}: {error}") from error
    check(identity, "no rows")
    repeats = len(groups[0, 0, "disabled", 0])
    check(repeats, "missing disabled case")
    expected = set(range(1, repeats + 1))
    for key, runs in groups.items():
        check(runs.keys() == expected, f"missing or unexpected repeat for {key}")
    return (cpu, rounds, repeats), groups


def summarize(files, requested=None):
    settings = None
    results = []
    for mode, file in zip(MODES, files, strict=True):
        try:
            actual, groups = read(file, mode)
            settings = settings or actual
            check(settings == actual, "CPU, rounds or repeat count differs across files")
            repeats = actual[2]
            check(requested is None or repeats == requested, f"expected {requested} repeats")
            enabled = groups[8, 0, "zero", 0][1]
            for key, runs in groups.items():
                row = runs[1].copy()
                check(all(run[f] == row[f] for run in runs.values() for f in SIZES),
                      f"sizes changed across repeats for {key}")
                # Each binary has one Context and one enabled store and Future type.
                check(row["context_bytes"] == enabled["context_bytes"],
                      f"context size changed for {key}")
                if key[0] == 0:
                    check(number(row["inline_bytes"]) < number(enabled["inline_bytes"]),
                          "disabled store must be smaller than enabled store")
                else:
                    for field in ("inline_bytes", "future_bytes"):
                        check(row[field] == enabled[field], f"{field} changed for {key}")
                del row["repeat"]
                row["repeats"] = repeats
                # Avoid float conversion of nanosecond counts, even for even-sized samples.
                with localcontext() as context:
                    context.prec = 50
                    for field in MEDIANS:
                        if row[field]:
                            row[field] = median(Decimal(run[field]) for run in runs.values())
                results.append(row)
        except (ValueError, csv.Error) as error:
            raise ValueError(f"{mode}: {error}") from error
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    for mode in MODES:
        parser.add_argument(mode, type=Path)
    parser.add_argument("--repeats", type=int)
    args = parser.parse_args()
    try:
        with ExitStack() as stack:
            files = [stack.enter_context(path.open(encoding="utf-8", newline=""))
                     for path in (args.base, args.broadcast, args.selective)]
            rows = summarize(files, args.repeats)
    except (ValueError, OSError) as error:
        parser.error(str(error))
    writer = csv.DictWriter(sys.stdout, ["repeats" if f == "repeat" else f for f in FIELDS],
                            lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
