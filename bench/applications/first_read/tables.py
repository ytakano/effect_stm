"""Check a replayed first-read stage and summarize complete paired blocks."""
import csv
import io
from itertools import combinations
import math
import re
from statistics import median

from ..optimization import stats
from ..records import encode, integer, require
from . import design, observe, pmu
from .run import input_check


def _u64(x):
    return integer(x) and x < 2**64


def _sha256(value):
    return isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value)


def _sample(stage, spec, sample, seen):
    start, end = sample["start"], sample["end"]
    require(_u64(start) and _u64(end) and start < end, "invalid RAW interval")
    rate, p99 = sample["rate"], sample["p99"]
    # Positive u64 work totals and nanosecond durations bound every possible
    # rate, including the sum of STAMP's individual worker rates.
    require(type(rate) in (int, float) and 1e9 / 2**64 <= rate <= 2**64 * 1e9, "invalid rate")
    require(_u64(p99) and p99 > 0 if spec["mode"] == "all" else p99 is None, "invalid p99")
    require(all(_u64(sample[k]) for k in observe.COUNTERS), "invalid transaction count")
    calls, limits = sample["calls"], sample["limits"]
    units, success = sample["units"], sample["success"]
    conflicts = sample["conflicts"]
    require(0 < units and success <= units and 0 < calls and limits <= calls
            and conflicts >= 8 * limits and sample["attempts"] == calls - limits + conflicts <= 8 * calls,
            "inconsistent transaction counts")
    if spec["suite"] == "stamp":
        require(end - start >= 150_000_000, "incomplete STAMP probe")
        require(_sha256(sample["input_sha256"]), "invalid STAMP input hash")
        input_check(seen, spec, sample)
    else:
        require(sample["input_sha256"] is None and success + limits == calls == units == observe.CALLS * spec["workers"],
                "wrong short workload totals")
        if stage == "contend":
            elapsed, overlap = sample["elapsed_ns"], sample["overlap_ns"]
            require(_u64(elapsed) and _u64(overlap) and 0 < overlap <= elapsed <= end - start
                    and success > 0 and rate == success * 1e9 / elapsed
                    and (p99 is None or p99 <= elapsed), "invalid contended timing")
        else:
            require(limits == conflicts == 0, "unexpected short conflict")
        require(p99 is None or p99 <= end - start, "short p99 outside process")

    if stage != "contend":
        require("overlap_ns" not in sample, "unexpected worker overlap")
    if stage != "pmu":
        require({"counts", "runtime_ns"}.isdisjoint(sample)
                and (stage == "contend" or "elapsed_ns" not in sample), "PMU data in a timing run")
        return
    counts = sample["counts"]
    require(isinstance(counts, dict) and counts.keys() == set(pmu.EVENTS)
            and all(_u64(x) for x in counts.values()) and all(counts[k] for k in pmu.EVENTS[:3]),
            "missing or inactive PMU event")
    elapsed, runtime = sample["elapsed_ns"], sample["runtime_ns"]
    require(_u64(elapsed) and 0 < elapsed <= end - start and _u64(runtime) and runtime > 0
            and rate == success * 1e9 / elapsed, "invalid PMU timing")


def _validate(info):
    study, stage, blocks = info["study"], info["stage"], info["blocks"]
    require(study in design.ARMS and info["layout"] in design.LAYOUTS and integer(blocks),
            "invalid first-read experiment")
    require(all(_sha256(info[key]) for key in ("binary", "short", "source", "header")), "invalid digest")
    perf = info["perf"]
    require(isinstance(perf, str) and perf.strip() if stage == "pmu" else perf is None,
            "wrong perf evidence")
    rows = info["results"]
    require(isinstance(rows, list), "missing results")
    seen = {}
    for plan, row in zip(design.tasks(study, stage, blocks), rows, strict=True):
        # JSON comparison distinguishes bools and floats from integer plan fields.
        require(encode(row["plan"]) == encode(plan), "foreign or reordered task")
        require(integer(row["retries"]) and row["retries"] < 10, "invalid clock retries")
        require(isinstance(row["results"], list), "missing samples")
        for arm, sample in zip(plan["order"], row["results"], strict=True):
            require(sample["arm"] == arm, "wrong arm order")
            _sample(stage, plan["spec"], sample, seen)

    # The screen stores one row per case but runs all cases for an arm together.
    width = len(design.conditions(stage)) if stage == "screen" else 1
    previous = processes = retries = 0
    for i in range(0, len(rows), width):
        group = rows[i:i + width]
        require(all(r["retries"] == group[0]["retries"] for r in group), "mixed batch retries")
        retries += group[0]["retries"]
        for process in zip(*(r["results"] for r in group), strict=True):
            processes += 1
            for sample in process:
                require(previous <= sample["start"], "overlapping or reordered RAW intervals")
                previous = sample["end"]
    env = info["environment"]
    require(env["comparison"] == study and env["suite"] == stage and env["clocksource"] == "hpet"
            and integer(env["pairs"]) and env["pairs"] == blocks and integer(env["windows"]) and env["windows"] == 1,
            "wrong measurement window")
    # A rejected attempt ran at least one arm, at most the whole group.
    require(integer(env["processes"]) and processes + retries <= env["processes"]
            <= processes + retries * len(design.ARMS[study]), "wrong process count")


def validate(info):
    """Reject an incomplete or inconsistent stage before computing any estimates."""
    try:
        _validate(info)
    except (KeyError, TypeError, OverflowError) as error:
        raise ValueError(f"malformed first-read stage: {error}") from error


def _conditions(info):
    # After validation every sequence below has exactly one sample per block,
    # in increasing block order, even when case and arm order rotate.
    groups = {}
    for row in info["results"]:
        spec = row["plan"]["spec"]
        data = groups.setdefault(design.key(spec), {})
        for sample in row["results"]:
            data.setdefault((sample["arm"], spec["mode"]), []).append(sample)
    for key, data in groups.items():
        base = dict(zip(stats.KEY, key, strict=True))
        yield dict(base, layout=info["layout"], study=info["study"], stage=info["stage"]), data


def _estimate(row, name, values):
    n = row["n"]
    require(len(values) == n and all(math.isfinite(v) for v in values), "incomplete or invalid series")
    if n in stats.RANK:
        result = stats.interval(values, n)
        mid, low, high = result["median"], result["low"], result["high"]
    else:
        mid, low, high = median(values), None, None
    row[name], row[name + "_low"], row[name + "_high"] = mid, low, high


def summary(info):
    """Compare right to left within each block, separating throughput and latency."""
    validate(info)
    require(info["stage"] != "pmu", "PMU runs have no latency pairs")
    rows = []
    for base, data in _conditions(info):
        for left, right in combinations(design.ARMS[info["study"]], 2):
            row = dict(base, left=left, right=right, n=info["blocks"])
            a, b = data[left, "none"], data[right, "none"]
            values = {
                "speed": [y["rate"] / x["rate"] for x, y in zip(a, b, strict=True)],
                "p99": [y["p99"] / x["p99"] for x, y in zip(data[left, "all"], data[right, "all"], strict=True)],
                "success": [stats.fraction_delta(y, x, "success", "units") for x, y in zip(a, b, strict=True)],
                "limit": [stats.fraction_delta(y, x, "limits", "calls") for x, y in zip(a, b, strict=True)],
            }
            for name, series in values.items():
                _estimate(row, name, series)
                tie = 1 if name in ("speed", "p99") else 0
                larger = name in ("speed", "success")
                row[name + "_wins"] = sum(v > tie if larger else v < tie for v in series)
            rows.append(row)
    return rows


def counters(info):
    """Report per-success PMU events and running time relative to worker time."""
    validate(info)
    require(info["stage"] == "pmu", "missing PMU stage")
    rows = []
    for base, data in _conditions(info):
        for arm in design.ARMS[info["study"]]:
            row = dict(base, arm=arm, n=info["blocks"])
            samples = data[arm, "none"]
            for name in pmu.EVENTS:
                _estimate(row, name, [s["counts"][name] / s["success"] for s in samples])
            coverage = [s["runtime_ns"] / s["elapsed_ns"] for s in samples]
            row.update(coverage=median(coverage), coverage_min=min(coverage), coverage_max=max(coverage))
            rows.append(row)
    return rows


def csv_bytes(rows):
    require(rows and all(row.keys() == rows[0].keys() for row in rows), "empty or inconsistent CSV")
    output = io.StringIO(newline="")
    writer = csv.DictWriter(output, fieldnames=list(rows[0]), lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
    return output.getvalue().encode()
