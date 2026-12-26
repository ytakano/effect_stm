#!/usr/bin/env python3
"""One fresh G3 trajectory. Wall time and peak RSS belong to the supervisor."""

import argparse
import json
import os
from pathlib import Path
import sys

from models import Model, PYTHON, require


def backend(method):
    if method == "mod":
        if Path(sys.executable).resolve() != PYTHON.resolve():
            os.execv(PYTHON, [str(PYTHON), "-B", *sys.argv])
        import modsim
        return modsim
    import kasim
    return kasim


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--case", choices=["social", "chain", "branch"], required=True)
    p.add_argument("--shape", choices=["one", "many", "ring", "star"], required=True)
    p.add_argument("--size", type=int, choices=[64, 1024, 16384], required=True)
    p.add_argument("--prob", type=int, choices=[0, 1, 2], required=True)
    p.add_argument("--method", choices=["mod", "kasim"], required=True)
    p.add_argument("--clock", choices=["continuous"], default="continuous")
    p.add_argument("--workers", type=int, choices=[1], default=1)
    p.add_argument("--batch", type=int, default=1024)
    p.add_argument("--seed", type=int, required=True)
    p.add_argument("--initial-seed", type=int, default=42)
    p.add_argument("--cpus", type=int, required=True)
    p.add_argument("--observe", action="store_true")
    a = p.parse_args()
    require(0 <= a.seed < 1 << 32, "external seed out of range")
    os.sched_setaffinity(0, {a.cpus})
    require(os.sched_getaffinity(0) == {a.cpus}, "affinity")
    os.environ["OPENBLAS_NUM_THREADS"] = os.environ["OMP_NUM_THREADS"] = "1"
    m = Model(a.case, a.size, a.shape, a.prob, a.initial_seed)
    result = dict(vars(a), cpus=[a.cpus], status="ok", invariants=True, init_ns=None,
                  process_ns=None, requests=None, changes=None, attempts=None, conflicts=None,
                  retry_limits=None, rejected=None, input_hash=m.input_hash, state_hash=None,
                  version_mode="NA", groups=None, group_words=None, fallback=None)
    if a.prob:
        result.update(status="unsupported", fallback="dynamic social graph only validated for N=3")
    else:
        result.update(backend(a.method).simulate(m, a.seed, a.observe))
    print(json.dumps(result, allow_nan=False))


if __name__ == "__main__":
    main()
