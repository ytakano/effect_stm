"""Freeze G3 distribution criteria before sampling and resume complete blocks."""

import argparse
from concurrent.futures import ProcessPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import time

from models import HERE, KASIM, Model, PYTHON, TOOLS, require
from pilot import arguments, conditions


GRAPH = HERE.parent / "graph/target/release/graph-eval"
METHODS = ("ss-auto", "mod", "kasim")
BLOCK = 128
LARGE_N = 1024
FIRST_N = 4096
INITIAL = 42
BUDGET_NS = 350_000_000


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def executables(graph):
    files = [HERE / f for f in ("kasim.py", "modsim.py", "models.py", "run.py",
                                "collect.py", "pilot.py", "linux-64.lock")]
    files += [graph, KASIM, PYTHON.resolve(), TOOLS / "mod-env/lib/libmod.so",
              TOOLS / "mod-env/lib/mod/libpymod.so"]
    return {p.name: sha(p) for p in files}


def groups(pilots):
    chosen, excluded = [], []
    for n in (64, 1024):
        rows = pilots[n]
        require(len(rows) == 24, "pilot count")
        for cond in conditions(n):
            subset = [r for r in rows if all(r[k] == v for k, v in cond.items())]
            require(len(subset) == 4, "missing pilot condition")
            methods = ["ss-auto"]
            for method in METHODS[1:]:
                runs = [r for r in subset if r["method"] == method]
                require(sorted(r["initial_seed"] for r in runs) == [17, 23], "pilot seeds")
                if any(r["status"] != "ok" for r in runs):
                    reason = "pilot timeout"
                elif max(r["pilot_ns"] for r in runs) > BUDGET_NS:
                    reason = "sampling budget"
                else:
                    methods.append(method)
                    continue
                excluded.append(dict(cond, method=method, reason=reason))
            if len(methods) > 1:
                chosen.append(dict(cond, methods=methods))
    return chosen, excluded


def plan(out, graph):
    checks = out / "checks"
    graph_copy = TOOLS / "snapshots" / sha(graph) / "graph-eval"
    graph_copy.parent.mkdir(parents=True, exist_ok=True)
    if not graph_copy.exists():
        shutil.copy2(graph, graph_copy)
    require(sha(graph) == sha(graph_copy), "graph changed during copy")
    paths = {n: checks / f"pilot-{n}.jsonl" for n in (64, 1024)}
    pilots = {n: [json.loads(line) for line in f.read_text().splitlines()]
              for n, f in paths.items()}
    selected, excluded = groups(pilots)
    jobs = []

    def add(spec, methods, count):
        m = Model(**dict(case=spec["case"], n=spec["size"], shape=spec["shape"],
                         prob=spec["prob"], initial_seed=INITIAL))
        for method in methods:
            jobs.append(dict(spec, id=len(jobs), samples=count, method=method,
                             seed=10_000_000 + 100_000 * len(jobs),
                             input_hash=m.input_hash, initial_seed=INITIAL))

    for case in ("social", "chain", "branch"):
        social = case == "social"
        add(dict(case=case, size=3 if social else 4, shape="small", prob=int(social)),
            METHODS, FIRST_N)
    for spec in selected:
        methods = spec.pop("methods")
        add(spec, methods, LARGE_N)
    k = 3 * sum(j["shape"] != "small" and j["method"] != "ss-auto" for j in jobs)
    manifest = dict(version=1, created_ns=time.time_ns(), platform=platform.uname()._asdict(),
                    hashes=executables(graph_copy), pilot_sha256={f.name: sha(f) for f in paths.values()},
                    alpha=0.05, first_metrics=18, first_tolerance=0.05, dkw_metrics=k,
                    dkw_tolerance=0.22, pilot_max_ns=BUDGET_NS, block=BLOCK,
                    first_samples=FIRST_N, samples=LARGE_N, excluded=excluded, jobs=jobs)
    with (out / "manifest.json").open("x") as f:
        json.dump(manifest, f, indent=2, sort_keys=True)
    print("plan", len(jobs), "groups", k, "distribution comparisons")


def worker():
    cpus = sorted(os.sched_getaffinity(0))
    # Assign a distinct physical core per process, including all its children.
    with _cpu_lock:
        cpu = cpus[_cpu_index.value % len(cpus)]
        _cpu_index.value += 1
    os.sched_setaffinity(0, {cpu})


def gather(job, start, graph, target):
    cpu, = os.sched_getaffinity(0)
    method, case = job["method"], job["case"]
    small = job["shape"] == "small"
    model = Model(case, job["size"], job["shape"], job["prob"], job["initial_seed"])
    require(model.input_hash == job["input_hash"], "model changed")
    seed = job["seed"] + start
    if method == "ss-auto":
        if small:
            raw = subprocess.check_output([graph, "--first", case, "--samples", str(BLOCK),
                                           "--seed", str(seed)], timeout=60)
            samples = json.loads(raw)
        else:
            samples = []
            keys = ("case", "shape", "size", "prob", "initial_seed", "method")
            params = {k: job[k] for k in keys}
            params.update(cpus=cpu, clock="continuous", batch=1024, workers=1)
            for i in range(BLOCK):
                args = arguments(dict(params, seed=seed + i))
                row = json.loads(subprocess.check_output([graph, *args, "--observe"], timeout=60))
                require(row["input_hash"] == model.input_hash and row["status"] == "ok"
                        and row["invariants"] is True and row["method"] == method
                        and row["seed"] == seed + i, "graph command mismatch")
                samples.append({k: row[k] for k in ("seed", "changes", "observations")})
    else:
        if method == "mod":
            import modsim as engine
        else:
            import kasim as engine
        samples = []
        for i in range(BLOCK):
            row = engine.simulate(model, seed + i, observe=True)
            if not small:
                row = dict(seed=seed + i, changes=row["changes"], tool_nulls=row["tool_nulls"],
                           observations=row["observations"])
            samples.append(row)
    require(len(samples) == BLOCK and all(r["seed"] == seed + i for i, r in enumerate(samples)),
            "missing or reordered samples")
    data = dict(group=job["id"], method=method, input_hash=model.input_hash,
                first_seed=seed, cpu=cpu, samples=samples)
    temp = target.with_suffix(".part")
    temp.write_text(json.dumps(data, allow_nan=False, separators=(",", ":")) + "\n")
    temp.replace(target)
    return target.name


def collect(out, methods):
    m = json.loads((out / "manifest.json").read_text())
    graph = TOOLS / "snapshots" / m["hashes"]["graph-eval"] / "graph-eval"
    require(m["hashes"] == executables(graph), "implementation changed")
    folder = out / "checks" / "blocks"
    folder.mkdir(exist_ok=True)
    todo = []
    for j in m["jobs"]:
        if j["method"] in methods:
            for offset in range(0, j["samples"], BLOCK):
                target = folder / f'{j["id"]:02}-{offset:04}.json'
                if not target.exists():
                    todo.append((j, offset, graph, target))
    print("blocks to collect", len(todo), flush=True)
    import multiprocessing as mp
    from concurrent.futures import as_completed
    global _cpu_index, _cpu_lock
    context = mp.get_context("fork")
    _cpu_index, _cpu_lock = context.Value("i", 0), context.Lock()
    cpus = os.sched_getaffinity(0)
    with ProcessPoolExecutor(len(cpus), mp_context=context, initializer=worker) as pool:
        pending = [pool.submit(gather, *args) for args in todo]
        for i, f in enumerate(as_completed(pending)):
            try:
                name = f.result()
            except BaseException:
                for task in pending:
                    task.cancel()
                raise
            if i % 10 == 0 or i + 1 == len(todo):
                print(i + 1, "/", len(todo), name, flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("action", choices=["plan", "collect"])
    p.add_argument("out", type=Path)
    p.add_argument("--graph", type=Path, default=GRAPH)
    p.add_argument("--methods", nargs="+", choices=METHODS, default=METHODS)
    a = p.parse_args()
    if a.action == "plan":
        plan(a.out, a.graph)
    else:
        require(Path(sys.executable).resolve() == PYTHON.resolve(), "use target/g3/mod-env/bin/python")
        os.environ["OPENBLAS_NUM_THREADS"] = os.environ["OMP_NUM_THREADS"] = "1"
        collect(a.out, a.methods)
