"""Collect and replay one process from the single-binary SS first-read study."""

import os
import subprocess
import time

from bench.stamp import paired as stamp, runner, schedule
from ..matrix import CPUS, LIMITS
from ..optimization.environment import stamp_interval
from ..optimization.paired import CALLS, ENGINES
from ..records import decode, file_hash, integer, require
from . import design

# Work per complete round in each of the two frozen STAMP inputs.
UNITS = {"labyrinth": (96, 64), "intruder": (2048, 4096),
         "vacation": (4096, 4096), "kmeans": (2048 * 4, 2048 * 3)}
COUNTERS = ("success", "units", "calls", "limits", "attempts", "conflicts")
TRIALS = frozenset().union(*design.ARMS.values())


class ClockError(ValueError):
    """A transient clock rejection during collection invalidates the whole block."""


def _ordered(build):
    require(build["reuse"] == "off" and build["reuse_min"] == 16
            and build["reread"] is False and build["index"] == "none"
            and all(build[k] is (k in schedule.READ_OPTIONS["ordered"]) for k in schedule.READ_FEATURES),
            "expected an ordered release")


def identity(root):
    directory = root / "bin/ordered"
    build = stamp.identity(directory / "stm-bench")
    _ordered(build)
    return dict(build, short_sha256=file_hash(directory / "ss_search"))


def _case(spec, arm):
    require(arm in TRIALS, "unknown trial")
    require(spec["engine"] in ENGINES and spec["mode"] in ("none", "all")
            and integer(spec["workers"]), "invalid observation")
    case = spec.copy()
    if case.pop("suite") == "short":
        require(case.keys() == {"work", "workers", "engine", "mode"} and case["workers"] in (1, 7)
                and case["work"] in ("hot-inc", "private-inc", "read8", "read1"), "invalid short case")
    else:
        require(spec["suite"] == "stamp" and case["app"] in schedule.APPS
                and case.keys() == {"app", "variant", "workers", "engine", "mode", "seed", "series"}
                and integer(case["variant"]) and case["variant"] < 2
                and integer(case["seed"]) and 0 < case["seed"] < 2**64
                and case["workers"] in schedule.WORKERS and case["series"] in ("probe", "paired")
                and (case["engine"] == "ss" or case["app"] in ("labyrinth", "kmeans")),
                "invalid STAMP case or fallback to cell versions")
    return case


def run(root, spec, arm, probes):
    """Return even rejected observations so the caller can seal the entire attempt."""
    case = _case(spec, arm)
    directory = root / "bin/ordered"
    if spec["suite"] == "short":
        cmd = [directory / "ss_search", "short", case["work"], str(case["workers"]),
               case["engine"], case["mode"]]
        payload = None
    else:
        cmd = [directory / "stm-bench", "stamp", "probe" if case["series"] == "probe" else "group"]
        payload = runner.packed(dict(probes=probes, cases=[case]))
    start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    child = subprocess.run(cmd, input=payload, capture_output=True, pass_fds=runner.PASS_FDS,
                           env=dict(os.environ, EFFECT_STM_TRIAL=arm), timeout=LIMITS["seconds"])
    end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    return dict(start=start, end=end, code=child.returncode, error=child.stderr.decode(),
                data=decode(child.stdout) if child.stdout else None)


def _exit(raw, short):
    """Classify clock errors only after checking any emitted transaction results."""
    code, error = raw["code"], raw["error"]
    require(type(code) is int and isinstance(error, str), "invalid process record")
    if code == 1:
        if short:
            prefix = "Error: short setup: " if raw["data"] is None else "Error: "
            reason = error.removeprefix(prefix).strip()
            wide = raw["data"] is None and reason == "uncheckable: wide calibration bracket"
            retry = error.startswith(prefix) and (stamp.CLOCK_FAILURE.fullmatch(reason) or wide)
        else:
            retry = stamp.clock_failure("group exited 1 " + error)
        if retry:
            raise ClockError(error.strip())
    require(code == 0 and error == "", f"measurement exited {code} {error[:2048]}")


def _trial(data, arm, cell, build):
    effective = arm if cell else "off"
    reuse = "matched" if effective in (
        "matched", "single", "leading", "split", "wide", "compact", "joint", "both", "tail",
        "early", "early-one", "bound", "bound-one", "matched-ro",
    ) else "off"
    _ordered(build)
    require(data["build_reuse"] == build["reuse"] and data["reuse_min"] == build["reuse_min"]
            and data["trial"] == arm and data["effective_trial"] == effective
            and data["reuse"] == reuse, "wrong trial or reuse setting")


def _short(directory, case, arm, build, raw):
    data = raw["data"]
    cell = case["engine"] == "ss"
    _trial(data, arm, cell, build)
    require(data["index"] == build["index"]
            and all(data[key] is build[key] for key in ("reread", *schedule.READ_FEATURES))
            and data["effective_reread"] is False and data["effective_ordered"] is cell,
            "different short build")
    work, n = case["work"], case["workers"]
    require(data["work"] == work and data["engine"] == ENGINES[case["engine"]]
            and data["workers"] == n and data["latency"] is (case["mode"] == "all"),
            "wrong short case")
    records = data["records"]
    require(len(records) == n and integer(data["calls"]) and data["calls"] == CALLS * n
            and integer(data["done"]) and data["done"] == sum(w["done"] for w in records),
            "wrong short totals")
    read_only = work in ("read1", "read8")
    values = list(range(1024)) if read_only else [0] * 1024
    for i, w in enumerate(records):
        require(w["cpu"] == CPUS[i] and raw["start"] <= w["start"] < w["end"] <= raw["end"],
                "foreign short worker")
        require(all(integer(w[k]) for k in ("done", "attempts", "conflicts"))
                and w["done"] <= CALLS and w["attempts"] == w["done"] + w["conflicts"] <= 8 * CALLS
                and w["conflicts"] >= 8 * (CALLS - w["done"]), "wrong short attempts")
        if n == 1 or work != "hot-inc":
            require(w["done"] == CALLS and not w["conflicts"], "unexpected short conflict")
        if not read_only:
            values[0 if work == "hot-inc" else i * 16] += w["done"]
    require(data["final_values"] == values and all(integer(v) for v in data["final_values"]),
            "wrong short final values")
    _exit(raw, short=True)
    elapsed = max(w["end"] for w in records) - min(w["start"] for w in records)
    p99 = data["p99_ns"]
    require(data["elapsed_ns"] == elapsed and (p99 is not None) == data["latency"]
            and (p99 is None or 0 < p99 <= elapsed), "wrong short timing")
    timing = {}
    if work == "hot-inc" and n == 7:
        require(data["done"] > 0, "no successful contended increments")
        overlap = min(w["end"] for w in records) - max(w["start"] for w in records)
        require(integer(overlap) and 0 < overlap <= elapsed, "no common worker overlap")
        timing.update(elapsed_ns=elapsed, overlap_ns=overlap)
    result = subprocess.run([directory / "ss_search", "verify"], input=runner.packed(data) + b"\n",
                            capture_output=True, pass_fds=runner.PASS_FDS, timeout=LIMITS["seconds"])
    require(result.returncode == 0 and result.stdout == b"ok\n" and not result.stderr,
            f"invalid short replay {result.stderr[:512]!r}")
    return dict(rate=data["done"] * 1e9 / elapsed, success=data["done"], units=data["calls"],
                calls=data["calls"], limits=data["calls"] - data["done"], p99=p99,
                attempts=sum(w["attempts"] for w in records), conflicts=sum(w["conflicts"] for w in records),
                input_sha256=None, **timing)


def _stamp_counts(row):
    # Rust checks each trace before finishing counter validation. A clock
    # rejection must not mask a bad worker offset by another worker's retries.
    workers = [w["counts"] for w in row["workers"]]
    require(len(workers) == row["case"]["workers"], "missing STAMP worker")
    for w in workers:
        require(all(integer(w[k]) for k in COUNTERS) and w["success"] <= w["units"]
                and w["limits"] <= w["calls"] and w["conflicts"] >= 8 * w["limits"]
                and w["attempts"] == w["calls"] - w["limits"] + w["conflicts"] <= 8 * w["calls"],
                "invalid STAMP worker counts")
    counts = row["counts"]
    require(all(integer(counts[k]) and counts[k] == sum(w[k] for w in workers) for k in COUNTERS)
            and counts["units"] > 0 and counts["calls"] > 0, "invalid STAMP totals")


def _stamp(directory, case, arm, probes, build, raw):
    rows = raw["data"]
    require(len(rows) == 1 and rows[0]["case"] == case, "missing or foreign STAMP case")
    row = rows[0]
    details, counts = row["details"], row["counts"]
    _trial(details, arm, case["engine"] == "ss", build)
    # The paired checker's optional reuse check assumes compile-time selection.
    # _trial checks both the build default and the effective runtime policy.
    stamp.check_row(row, {k: v for k, v in build.items() if k != "reuse"})
    require(details["units_per_round"] == UNITS[case["app"]][case["variant"]], "wrong STAMP input size")
    _stamp_counts(row)
    start, end = stamp_interval(row)
    require(raw["start"] <= start < end <= raw["end"] and row["sources"] == ["hpet", "hpet"],
            "foreign STAMP interval or clock")
    latency = row["latency"]["all"]
    timed = case["mode"] == "all"
    require(latency["n"] == (counts["calls"] if timed else 0), "wrong STAMP sample count")
    _exit(raw, short=False)
    require(row["rate"] > 0, "invalid STAMP rate")
    p99 = latency["p99"]
    require(integer(p99) and p99 > 0 if timed else p99 is None, "wrong STAMP latency")
    try:
        runner.invoke("verify", [dict(probes=probes, cases=[case], rows=rows)],
                      binary=directory / "stm-bench")
    except runner.MeasurementError as error:
        raise ValueError(f"invalid STAMP replay {error}") from error
    return dict(rate=row["rate"], p99=latency["p99"], input_sha256=details["input_sha256"],
                **{k: counts[k] for k in COUNTERS})


def check(root, spec, arm, probes, build, raw):
    """Replay the original Rust evidence before exposing any measurements."""
    case = _case(spec, arm)
    start, end = raw["start"], raw["end"]
    require(integer(start) and integer(end) and start < end, "invalid process interval")
    short = spec["suite"] == "short"
    if raw["data"] is None or (not short and raw["data"] == []):
        _exit(raw, short)
        raise ValueError("missing measurement output")
    directory = root / "bin/ordered"
    if short:
        result = _short(directory, case, arm, build, raw)
    else:
        result = _stamp(directory, case, arm, probes, build, raw)
    return dict(start=start, end=end, **result)
