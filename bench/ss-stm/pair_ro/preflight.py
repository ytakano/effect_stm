"""Verify one full round per workload, then check the recording windows separately."""
import argparse
from itertools import product
import os
from pathlib import Path

from measure import (ACTIVE, GUARD, LAYOUTS, MUTEXES, SHORT, check_input, checked_rows, jobs,
                     launch, latency, releases, require, runner, schedule)
from bench.stamp import check_recording
from report import metrics


def smoke_cases():
    configs = [(app, "ss") for app in schedule.APPS] + [
        (app, "ss-grouped") for app in ("labyrinth", "kmeans")]
    cases = [dict(app=a, variant=v, workers=w, engine=e, series="smoke", seed=101, mode=m)
             for (a, e), v, w, m in product(configs, (0, 1), schedule.WORKERS, ("none", "all"))]
    cases.extend(dict(app=a, variant=1, workers=7, engine=e, series="smoke", seed=101, mode="all")
                 for a, e in product(("intruder", "vacation"), ("ss-grouped", "mutex")))
    return cases


def smoke(root, builds):
    require(os.sched_getaffinity(0) == set(range(0, 16, 2)), "run smoke on all eight cores")
    cases = smoke_cases()
    seen = {}
    for name, build in builds.items():
        for layout in LAYOUTS:
            runner.BINARY = root/name/layout/"stm-bench"
            rows = runner.invoke("smoke", [0, cases])
            require([r["case"] for r in rows] == cases, "incomplete smoke cases")
            for row in rows:
                require(row["counts"]["rounds"] == 1, "expected one full round")
                if row["case"]["engine"] == "ss-grouped":
                    schedule.check_backend(row)
                check_input(seen, row)
                latency(row, build["request"])
            print(name, layout, len(rows), "complete rounds", flush=True)


def probe(root, builds):
    require(os.sched_getaffinity(0) == {0}, "run probes on CPU 0")
    runner.BINARY = root/"pair/normal/stm-bench"
    probes = runner.invoke("preflight")
    require(probes["session"]["before"]["source"] == "hpet", "expected HPET")
    seen = {}
    for name in ("base", "ordered", "pair", *MUTEXES):
        for mode in ("none", "all", "request"):
            if name == "base" and mode == "request":
                continue
            private = [] if mode == "request" else SHORT[:2] if name in MUTEXES else SHORT
            batches = [[c] for c in private] + [ACTIVE if name in MUTEXES else list(dict.fromkeys(ACTIVE+GUARD))]
            for cases in batches:
                plan = dict(layout="normal", cases=cases, mode=mode, seed=101)
                raw = launch(root, builds, probes, plan, name)
                require(not raw["error"] and not raw["code"], raw["error"])
                for row in checked_rows(root, probes, plan, raw):
                    check_input(seen, row)
                    metrics(row, mode)
            print(name, mode, "verification passed", flush=True)


def recording(root, builds):
    require(os.sched_getaffinity(0) == {0}, "run the recording audit on CPU 0")
    for name in builds:
        runner.BINARY = check_recording.BINARY = root/name/"normal/stm-bench"
        cases = []
        for mode in ("none", "all"):
            plan = dict(cases=list(dict.fromkeys(ACTIVE+GUARD)), mode=mode, seed=101)
            cases.extend(jobs(plan, "pair"))
            if name != "base":
                cases.extend(jobs(dict(plan, cases=ACTIVE), "pair-mutex"))
        print(name, flush=True)
        check_recording.audit_recording(cases=cases)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    actions = {f.__name__: f for f in (smoke, probe, recording)}
    parser.add_argument("action", choices=actions)
    parser.add_argument("build", type=Path)
    args = parser.parse_args()
    actions[args.action](args.build, releases(args.build))
