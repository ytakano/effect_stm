"""Separate resource-limited screen at N=16384, excluded from the G3 gate."""

import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
from time import monotonic_ns

from models import HERE
from pilot import arguments, conditions


def screen(cpu, out):
    limit = 2 << 30
    timeout = 3
    with out.open("x") as f:
        for j, condition in enumerate(conditions(16384)):
            for r, initial in enumerate((17, 23)):
                for k, method in enumerate(("kasim", "mod")[::(-1) ** r]):
                    params = dict(condition, method=method, initial_seed=initial,
                                  seed=91000 + j * 4 + r * 2 + k, cpus=cpu)
                    command = ["prlimit", f"--as={limit}", "--core=0", "--", sys.executable,
                               "-B", str(HERE / "run.py"), *arguments(params), "--observe"]
                    begin = monotonic_ns()
                    with tempfile.TemporaryDirectory() as tmp:
                        with subprocess.Popen(command, text=True, start_new_session=True,
                                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                              env=dict(os.environ, TMPDIR=tmp)) as proc:
                            try:
                                data, err = proc.communicate(timeout=timeout)
                            except subprocess.TimeoutExpired:
                                os.killpg(proc.pid, signal.SIGKILL)
                                proc.wait()
                                result = dict(params, status="timeout")
                            else:
                                if proc.returncode:
                                    result = dict(params, status="error", error=err[-4096:],
                                                  exit_code=proc.returncode)
                                else:
                                    result = json.loads(data)
                    row = dict(result, pilot_ns=monotonic_ns() - begin, limit_s=timeout,
                               address_space_bytes=limit)
                    print(json.dumps(row), file=f, flush=True)
                    print(j, method, initial, row["status"], round(row["pilot_ns"]/1e9, 3),
                          flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--cpu", type=int, required=True)
    args = parser.parse_args()
    screen(args.cpu, args.out)
