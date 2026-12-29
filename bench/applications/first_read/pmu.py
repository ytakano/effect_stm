"""Collect user-space PMU counts in a separate run of the short workload."""

import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import time

from bench.stamp import runner
from ..records import decode, require
from . import observe


EVENTS = ("cycles", "instructions", "branches", "branch-misses", "cache-misses")
DISABLED = "Events disabled\n"
BARRIERS = DISABLED + "Events enabled\n" + DISABLED


def _case(spec, arm):
    require(spec["suite"] == "short" and spec["workers"] == 1 and spec["mode"] == "none",
            "PMU requires one untimed short worker")
    return observe._case(spec, arm)


def run(root, spec, arm, probes):
    """Keep the control transcript on stderr and the unscaled CSV in perf."""
    case = _case(spec, arm)
    with tempfile.TemporaryDirectory() as directory:
        ctl, ack, output = (Path(directory) / name for name in ("ctl", "ack", "stat"))
        os.mkfifo(ctl, 0o600)
        os.mkfifo(ack, 0o600)
        # Pin the group so the kernel cannot rotate it in and out between polls.
        events = "{" + ",".join(name + ":u" for name in EVENTS) + "}:D"
        cmd = ["perf", "stat", "-D", "-1", f"--control=fifo:{ctl},{ack}",
               "--no-scale", "-x", ";", "-e", events, "-o", output, "--",
               root / "bin/ordered/ss_search", "short", case["work"], "1", case["engine"], "none"]
        env = dict(os.environ, LC_ALL="C", FIRST_PERF_DIR=directory, EFFECT_STM_TRIAL=arm)
        start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        with subprocess.Popen(cmd, env=env, pass_fds=runner.PASS_FDS, start_new_session=True,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
            try:
                stdout, stderr = child.communicate(timeout=10)
            except BaseException:
                # A worker awaiting an acknowledgement can outlive perf.
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                raise
        end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        return dict(start=start, end=end, code=child.returncode, error=stderr.decode(),
                    data=decode(stdout) if stdout else None,
                    perf=output.read_text() if output.exists() else "")


def _counts(csv):
    require(isinstance(csv, str), "missing perf output")
    counts = {}
    duration = None
    for line in csv.splitlines():
        if not line or line.startswith("# started on "):
            continue
        fields = line.split(";")
        require(len(fields) == 7, f"invalid perf row {line!r}")
        value, unit, event, runtime, running, _, _ = fields
        name = event.removesuffix(":u")
        require(event == name + ":u" and name in EVENTS and name not in counts,
                f"unexpected perf event {event!r}")
        require(not unit and re.fullmatch("[0-9]+", value) and int(value) < 2**64,
                f"invalid perf count {line!r}")
        require(re.fullmatch("[1-9][0-9]*", runtime) and int(runtime) < 2**64 and running == "100.00"
                and duration in (None, runtime), f"inactive or multiplexed group {line!r}")
        duration = runtime
        counts[name] = int(value)
    require(counts.keys() == set(EVENTS) and all(counts[name] for name in EVENTS[:3]),
            "missing or inactive perf counters")
    # perf reports time running in nanoseconds, separately from wall time.
    return counts, int(duration)


def check(root, spec, arm, probes, build, raw):
    """Validate the perf barriers and replay the same Rust evidence as a timing run."""
    _case(spec, arm)
    # Setup clock failures occur before the worker can enable the group.
    prefix = DISABLED if raw["data"] is None and raw["code"] == 1 else BARRIERS
    error = raw["error"]
    require(isinstance(error, str) and error.startswith(prefix),
            f"missing perf barriers, exit {raw['code']} {str(error)[:512]}")
    result = observe.check(root, spec, arm, probes, build, dict(raw, error=error[len(prefix):]))
    counts, runtime_ns = _counts(raw.get("perf"))
    return dict(result, counts=counts, runtime_ns=runtime_ns, elapsed_ns=raw["data"]["elapsed_ns"])
