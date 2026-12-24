"""Summarize the three host runs in docs/retry_validation.md as CSV."""

import argparse
import csv
import re
import sys
from pathlib import Path
from statistics import median

NAMES = "tl2 dctl dcotl 2plsf multiverse norec".split()
BACKENDS = ["global-try"] + [f"{name}-bounded{width}" for width in ("", "-64") for name in NAMES]
COUNTS = "updates successes attempts conflicts".split()
WAIT = "retries resubmissions suspensions wakes spurious still_false".split()
RATIO = "resubmissions_per_success"
SIZES = "slots ordinary enabled registry port context future".split()
TIMES = "p50_ns p95_ns p99_ns max_ns".split()
MEDIANS = ["updates_s", *TIMES[:-1]]
REPEATS = ("1", "2", "3")


def check(condition, message):
    if not condition:
        raise ValueError(message)


def read(text, n, cost):
    records = {}
    for line in text.splitlines():
        kind, *pairs = line.split()
        fields = dict(pair.split("=") for pair in pairs)
        check(len(fields) == len(pairs), f"duplicate field in {line}")
        key = (kind, fields.pop("role" if kind == "pin" else "backend"), fields.pop("case", ""))
        check(key not in records, f"duplicate record {key}")
        records[key] = fields

    def take(kind, backend, case, columns):
        key = kind, backend, case
        data = records.pop(key)
        check(data.keys() == set(columns), f"wrong fields for {key}: {data.keys()}")
        for field in columns:
            if field != RATIO:
                check(data[field].isdecimal(), f"invalid {field} in {key}")
                data[field] = int(data[field])
        return data

    rows = {}
    n = n or int(records["rate", BACKENDS[0], "ordinary"]["updates"]) // 2
    check(1 <= n <= 1_000_000, "invalid round count")

    def latency(backend, case, samples):
        data = take("latency", backend, case, ["samples", *TIMES])
        times = [data[k] for k in TIMES]
        check(data["samples"] == samples and times == sorted(times), f"bad latency {backend} {case}")
        return data

    def run(backend, case, readers=0, extra=0):
        threaded = case == "threaded"
        updates = n if threaded else 2 * n
        successes = updates + readers
        columns = COUNTS + (WAIT + [RATIO] if readers else [])
        if not threaded:
            columns += ["elapsed_ns", "updates_s"]
        data = take("counts" if threaded else "rate", backend, case, columns)
        if not threaded:
            elapsed = data.pop("elapsed_ns")
            check(elapsed and abs(data["updates_s"] - updates * 1e9 / elapsed) <= 0.50001,
                  f"inconsistent rate {backend} {case}")
        if readers:
            data.update(latency(backend, case, readers + extra))
        else:
            data.update(dict.fromkeys(WAIT, 0), resubmissions_per_success="0.0000")
        attempts = data["attempts"] - data["conflicts"]
        retries = 2 * readers + extra
        check(data["updates"] == updates and data["successes"] == successes
              and attempts == successes + retries and data["attempts"] <= 8 * attempts
              and data["retries"] == data["resubmissions"] == retries
              and data[RATIO] == f"{retries / successes:.4f}"
              and data["still_false"] == extra
              and (threaded or data["spurious"] == 0)
              and data["suspensions"] == data["wakes"] == readers + extra + data["spurious"],
              f"inconsistent counts {backend} {case}")
        rows[backend, case] = dict(data, attempts_nonconflict=attempts)

    pins = None
    for backend in BACKENDS:
        run(backend, "ordinary")
        if cost:
            size = take("size", backend, "", SIZES)
            check(size["slots"] == 4 and all(size.values()), f"bad sizes {backend}")
            rows[backend, "size"] = size
            run(backend, "zero")
            run(backend, "one", n)
            run(backend, "same", 4 * n)
            run(backend, "mixed", 4 * n, 2 * n)
    if cost:
        for case in ("register", "unregister"):
            rows["host", case] = latency("host", case, n)
        run("tl2-bounded-64", "threaded", n)
        threads = [take("pin", role, "", ["tid", "allowed"]) for role in ("writer", "reader")]
        check(0 < threads[0]["tid"] != threads[1]["tid"] > 0, "invalid thread IDs")
        pins = tuple(thread["allowed"] for thread in threads)
    check(not records, f"unexpected records: {list(records)}")
    return n, pins, rows


def summarize(directory):
    n = None
    runs = {}
    seen = {}
    builds = {}
    paths = sorted(p for prefix in ("old", "new", "cost") for p in directory.glob(prefix + "-*.log"))
    for path in paths:
        try:
            revision, *cpu, i = path.stem.split("-")
            cost = revision == "cost"
            header, _, text = path.read_text().partition("\n")
            match = re.fullmatch(r"run name=(\S+) sha256=([0-9a-f]{64})", header)
            check(match and match[1] == path.stem, "missing or incorrect run header")
            check(builds.setdefault(revision, match[2]) == match[2], "inconsistent build hash")
            check(text not in seen, f"duplicate of {seen.get(text)}")
            seen[text] = path.name
            n, pins, rows = read(text, n, cost)
            check(cpu == ([str(pins[1])] if cost else []) and i in REPEATS, "wrong filename")
            runs.setdefault(pins or revision, {})[i] = rows
        except (KeyError, ValueError) as error:
            raise ValueError(f"{path}: {error}") from error

    pairs = [pair for pair in runs if isinstance(pair, tuple)]
    check(len(pairs) == 2 and len(runs) == 4 and all(len(r) == 3 for r in runs.values()),
          "expected old, new and two CPU placements, three runs each")
    check(len(set(builds.values())) == 3, "expected distinct old, new and cost binaries")
    same, other = sorted(pairs, key=lambda pair: pair[0] != pair[1])
    check(same[1] == same[0] == other[0], "expected a common writer and one colocated reader")
    for backend in BACKENDS:
        sizes = [r[backend, "size"] for key in (same, other) for r in runs[key].values()]
        check(all(size == sizes[0] for size in sizes), f"size mismatch for {backend}")

    for group in ("old", "new", same, other):
        a, b, c = (runs[group][i] for i in REPEATS)
        for key in a:
            backend, case = key
            if case == "threaded":
                case += "_same_cpu" if group == same else "_other_cpu"
            elif group == other:
                continue
            elif isinstance(group, str):
                case = group
            row = dict(backend=backend, case=case)
            for field in a[key]:
                values = [run[key][field] for run in (a, b, c)]
                if field in MEDIANS:
                    row[field] = median(values)
                elif field == "max_ns":
                    row[field] = max(values)
                else:
                    row[field] = values[0] if len(set(values)) == 1 else "/".join(map(str, values))
            yield row


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    try:
        results = list(summarize(parser.parse_args().directory))
    except (ValueError, OSError) as error:
        parser.error(str(error))
    writer = csv.DictWriter(sys.stdout, ["backend", "case", "updates_s", "samples", *TIMES,
                                         *COUNTS, "attempts_nonconflict", *WAIT, RATIO, *SIZES])
    writer.writeheader()
    writer.writerows(results)
