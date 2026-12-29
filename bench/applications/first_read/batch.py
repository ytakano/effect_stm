"""Run a sequence of STAMP probes in one process with a single trial selection."""

import os
import re
import subprocess
import time

from bench.stamp import runner
from ..optimization.environment import stamp_interval
from ..records import decode, integer, require
from . import observe


def _cases(specs, arm):
    cases = [observe._case(spec, arm) for spec in specs]
    require(cases and all(c.get("series") == "probe" for c in cases), "expected STAMP probes")
    require(len({(c["mode"], c["seed"]) for c in cases}) == 1, "mixed STAMP modes or seeds")
    conditions = {(c["app"], c["variant"], c["engine"], c["workers"]) for c in cases}
    require(len(conditions) == len(cases), "duplicate STAMP condition")
    return cases


def run(root, specs, arm, probes):
    payload = runner.packed(dict(probes=probes, cases=_cases(specs, arm)))
    cmd = [root / "bin/ordered/stm-bench", "stamp", "probe"]
    start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    child = subprocess.run(cmd, input=payload, capture_output=True, pass_fds=runner.PASS_FDS,
                           env=dict(os.environ, EFFECT_STM_TRIAL=arm), timeout=300)
    end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    return dict(start=start, end=end, code=child.returncode, error=child.stderr.decode(),
                data=decode(child.stdout) if child.stdout else None)


def check(root, specs, arm, probes, build, raw):
    """Replay a complete batch or validate the prefix through its rejected row."""
    cases = _cases(specs, arm)
    rows = [] if raw["data"] is None else raw["data"]
    require(isinstance(rows, list) and len(rows) <= len(cases), "invalid STAMP batch length")
    require([row["case"] for row in rows] == cases[:len(rows)], "foreign or reordered STAMP batch")
    results, inputs = [], {}
    previous = raw["start"]
    try:
        if not rows:
            observe._exit(raw, short=False)
        for i, row in enumerate(rows):
            case = cases[i]
            start, end = stamp_interval(row)
            require(integer(start) and integer(end) and previous <= start < end <= raw["end"],
                    "overlapping or foreign STAMP intervals")
            previous = end
            key = case["app"], case["variant"]
            digest = row["details"]["input_sha256"]
            require(inputs.setdefault(key, digest) == digest, "input changed within STAMP batch")
            # Rust emits each row before propagating a trace rejection. All
            # earlier rows passed and must also pass the offline Rust replay.
            single = dict(raw, data=[row])
            if i + 1 < len(rows):
                single.update(code=0, error="")
            sample = observe._stamp(root / "bin/ordered", case, arm, probes, build, single)
            results.append(dict(sample, start=start, end=end))
    except observe.ClockError:
        # Accept only the monitor message, optionally wrapped by anyhow with
        # the failing Case. An additional diagnostic must stop the experiment.
        reason = re.sub(r"^Error: (?:Case \{[^\n]*\}\n\nCaused by:\n +)?", "", raw["error"])
        require(observe.stamp.CLOCK_FAILURE.fullmatch(reason), "mixed STAMP failure")
        raise
    require(len(results) == len(cases), "incomplete STAMP batch")
    return results
