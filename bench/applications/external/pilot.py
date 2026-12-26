"""Measure G3 validation costs, including 2 limited runs of slow conditions."""

import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import sys
from time import monotonic_ns

from models import HERE, Model, require


def conditions(n):
    for case in ("social", "chain", "branch"):
        for shape in ("ring", "star") if case == "social" else ("one", "many"):
            yield dict(case=case, shape=shape, size=n, prob=0)


def arguments(values):
    return [arg for key, val in values.items() for arg in ("--" + key.replace("_", "-"), str(val))]


def pilot(out, n, cpu, timeout):
    with out.open("x") as f:
        for j, condition in enumerate(conditions(n)):
            for r, initial in enumerate((17, 23)):
                for k, method in enumerate(("kasim", "mod")[::(-1) ** r]):
                    params = dict(condition, method=method, initial_seed=initial,
                                  seed=81000 + j * 4 + r * 2 + k, cpus=cpu)
                    command = [sys.executable, "-B", str(HERE / "run.py"),
                               *arguments(params), "--observe"]
                    begin = monotonic_ns()
                    try:
                        with tempfile.TemporaryDirectory() as tmp:
                            with subprocess.Popen(command, text=True, start_new_session=True,
                                                  stdout=subprocess.PIPE,
                                                  env=dict(os.environ, TMPDIR=tmp)) as proc:
                                try:
                                    data, _ = proc.communicate(timeout=timeout)
                                except subprocess.TimeoutExpired:
                                    os.killpg(proc.pid, signal.SIGKILL)
                                    raise
                                require(proc.returncode == 0, "pilot failed")
                        result = json.loads(data)
                        m = Model(params["case"], n, params["shape"], 0, initial)
                        require(result["input_hash"] == m.input_hash, "pilot input")
                    except subprocess.TimeoutExpired:
                        result = dict(params, status="timeout")
                    row = dict(result, pilot_ns=monotonic_ns() - begin, limit_s=timeout)
                    print(json.dumps(row), file=f, flush=True)
                    print(n, params["case"], params["shape"], method, initial, row["status"],
                          round(row["pilot_ns"] / 1e9, 3), flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("output", type=Path)
    p.add_argument("--cpu", type=int, default=min(os.sched_getaffinity(0)))
    p.add_argument("--size", type=int, default=64)
    p.add_argument("--timeout", type=float, default=10)
    a = p.parse_args()
    pilot(a.output, a.size, a.cpu, a.timeout)
