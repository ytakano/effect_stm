"""Collect and replay complete blocks. The request meter is a separate build."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import subprocess
import time

from build import FEATURES, HERE, LAYOUTS, ROOT, digest, source_hash
from bench import hx90_snapshot
from bench.stamp import runner, schedule
from bench.stamp.runner import packed, require, sha

MUTEXES = {"ordered-mutex": "ordered", "pair-mutex": "pair"}
ACTIVE = [("intruder", v, n, "ss") for v in (0, 1) for n in (5, 7)] + [
    ("labyrinth", 1, 7, "ss")] + [("vacation", v, n, "ss") for v in (0, 1) for n in (3, 5, 7)]
GUARD = [("intruder", 1, 7, "ss")] + [
    ("labyrinth", v, n, engine) for engine in ("ss", "ss-grouped") for v, n in ((0, 3), (1, 7))]
SHORT = [("private-inc", 0, 7, "ss"), ("private-inc", 0, 1, "ss"), ("private-inc", 0, 1, "ss-grouped")]
SEEDS = {"guard": 1, "main": 13, "repeat": 25, "guard-repeat": 37}
UNITS = {"intruder": (2048, 4096), "labyrinth": (96, 64), "vacation": (4096, 4096)}
PROBE_NS = 150_000_000
CLOCK = re.compile(
    r"(?:inconsistent: TSC elapsed \d+ ns, RAW \d+ ns, tolerance \d+ ns(?: \(CPU \d+ requests \d+\.\.\d+\))?"
    r"|inconsistent: CPU \d+ and \d+ offset changed \d+ ns, bound \d+ ns"
    r"|uncheckable: CPU \d+ requests \d+\.\.\d+ uncovered RAW interval \d+ ns"
    r"|uncheckable: CPU \d+ near request \d+: Wide"
    r"|uncheckable: wide bracket retries exhausted)\s*\Z")


def plans(stage):
    # Two observations of the same legacy binary give a control for layout and run noise.
    active = ("ordered-mutex", "ordered", "pair-mutex", "pair")
    control = ("base", "aa", "ordered", "pair")
    guard = stage.startswith("guard")
    if guard:
        private = ("base", "pair-mutex", "ordered", "pair")
        batches = [([case], control if case[-1] == "ss-grouped" else private) for case in SHORT]
        batches.append((GUARD, control))
    else:
        batches = [(ACTIVE, active)]
    for layout in LAYOUTS:
        for group, (cases, arms) in enumerate(batches):
            for b in range(12):
                start = b * len(cases) // 12
                selected = cases[start:] + cases[:start]
                for offset, mode in enumerate(("none", "all") if guard else ("none", "all", "request")):
                    # Balanced positions and preceding arms across four blocks.
                    order = tuple(arms[(b + offset + i) % 4] for i in (0, 1, 3, 2))
                    seed = SEEDS[stage] + b
                    yield dict(layout=layout, group=group, mode=mode, seed=seed,
                               order=list(order), cases=[list(c) for c in selected])


def jobs(plan, arm):
    return [dict(app=a, variant=v, workers=w, engine="mutex" if arm in MUTEXES else e,
                 series="probe", seed=plan["seed"], mode="none" if plan["mode"] == "none" else "all")
            for a, v, w, e in plan["cases"]]


def build_name(plan, arm):
    # Measure each STM against the mutex in its own executable.
    name = {"aa": "base", **MUTEXES}.get(arm, arm)
    return name + ("-request" if plan["mode"] == "request" else "")


def check_builds(builds):
    require(builds.keys() == {*FEATURES, "pair-request", "ordered-request"}
            and builds["ordered"]["source"] == builds["pair"]["source"]
            and builds["ordered-request"]["source"] == builds["pair-request"]["source"]
            and len({d["source"] for d in builds.values()}) == 3
            and len({d["rustc"] for d in builds.values()}) == 1
            and len({d["private"] for d in builds.values()}) == 1, "different build sources or compilers")
    for name, data in builds.items():
        arm = name.split("-")[0]
        require(data["arm"] == arm and data["request"] is name.endswith("-request")
                and data["features"] == "stamp,version-groups" + FEATURES[arm]
                and set(data["layouts"]) == set(LAYOUTS), "foreign release")
        for binary in ("stm-bench",) if data["request"] else ("stm-bench", "ss_private"):
            layouts = list(data["layouts"].values())
            require(len({l[binary] for l in layouts}) == 3
                    and len({l[f"{binary}_objects"] for l in layouts}) == 1, "invalid relink")


def releases(root):
    builds = {name: json.loads((root/name/"build.json").read_text())
              for name in (*FEATURES, "ordered-request", "pair-request")}
    check_builds(builds)
    for name, data in builds.items():
        require(digest(root/name/"tree.txt") == data["tree"], "wrong dependency tree")
        for layout in LAYOUTS:
            for binary in ("stm-bench",) if data["request"] else ("stm-bench", "ss_private"):
                require(digest(root/name/layout/binary) == data["layouts"][layout][binary], "wrong binary")
    require(builds["ordered"]["source"] == source_hash(ROOT) == source_hash(root/"integrated")
            and builds["base"]["source"] == source_hash(root/"legacy")
            and builds["ordered-request"]["source"] == source_hash(root/"diagnostic")
            and builds["base"]["private"] == digest(HERE/"private.rs"), "changed build source")
    return builds


def invoke(command, data):
    start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    p = subprocess.run(command, input=packed(data), capture_output=True, timeout=300)
    end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    return dict(start=start, end=end, code=p.returncode, error=p.stderr.decode(),
                data=json.loads(p.stdout) if p.stdout else None)


def launch(root, builds, probes, plan, arm):
    name = build_name(plan, arm)
    cases = jobs(plan, arm)
    first = cases[0]
    short = first["app"] == "private-inc"
    binary = root/name/plan["layout"]/("ss_private" if short else "stm-bench")
    expected = builds[name]["layouts"][plan["layout"]][binary.name]
    require(digest(binary) == expected, "changed binary")
    if short:
        raw = invoke([binary, first["engine"], first["mode"]], probes["session"]["cal"][:first["workers"]])
    else:
        raw = invoke([binary, "stamp", "probe"], dict(probes=probes, cases=cases))
    require(digest(binary) == expected, "changed binary")
    return dict(arm=arm, binary=expected, **raw)


def retryable(raw):
    return bool(raw["code"] == 1 and CLOCK.search(raw["error"])
                and not re.search(r"panic|worker |Invalid|Capacity|Starved|Stm\(", raw["error"]))


def check_block(block, plan, builds, previous, rejected=False):
    n = len(block["records"])
    require(block["plan"] == plan and (0 < n <= len(plan["order"]) if rejected else n == len(plan["order"])),
            "wrong block or missing measurements")
    for i, raw in enumerate(block["records"]):
        arm = plan["order"][i]
        name = build_name(plan, arm)
        program = "ss_private" if plan["cases"][0][0] == "private-inc" else "stm-bench"
        failed = rejected and i == n - 1
        require(raw["arm"] == arm and raw["binary"] == builds[name]["layouts"][plan["layout"]][program]
                and previous <= raw["start"] < raw["end"]
                and (retryable(raw) if failed else not raw["code"] and not raw["error"]),
                "wrong arm, failure or overlapping run")
        previous = raw["end"]
    return previous


def check_input(seen, row):
    case = row["case"]
    if case["app"] != "private-inc":
        # Labyrinth and KMeans use frozen inputs. Worker count never changes the input.
        seed = case["seed"] if case["app"] in ("intruder", "vacation") else None
        key = case["app"], case["variant"], seed
        fingerprint = row["details"]["input_sha256"]
        require(re.fullmatch("[0-9a-f]{64}", fingerprint)
                and seen.setdefault(key, fingerprint) == fingerprint, f"different inputs for {key}")


def latency(row, request):
    timed = row["case"]["mode"] == "all"
    c = row["counts"]
    n = c["calls"] if timed else 0
    committed = n - c["limits"] if timed else 0
    expected = dict(all=n, committed=committed, reply=0)
    if request:
        expected["request"] = committed
    stats = row["latency"]
    require(stats.keys() == expected.keys(), "wrong meter")
    for name, count in expected.items():
        values = stats[name]
        q = [values[key] for key in ("p50", "p95", "p99", "max")]
        require(values["n"] == count, "invalid sample count")
        if count:
            require(all(type(x) is int and x > 0 for x in q) and sorted(q) == q
                    and 0 < values["mean"] <= q[-1], "invalid latency")
        else:
            require(q == [None]*4 and values["mean"] is None, "latency without samples")
    if not c["limits"]:
        require(stats["all"] == stats["committed"], "unexpected uncommitted call")
    if request and timed:
        require(committed and all(stats["request"][k] >= stats["committed"][k]
                for k in ("p50", "p95", "p99", "max", "mean")), "short request latency")
        if not c["limits"]:
            require(stats["request"] == stats["committed"] == stats["all"], "unexpected resubmission")


def short_row(raw, case):
    r = raw["data"]
    n = case["workers"]
    require((r["engine"], r["mode"], r["calls"]) == (case["engine"], case["mode"], n*200_000)
            and len(r["traces"]) == n, "wrong private case")
    for i, t in enumerate(r["traces"]):
        start, end = t["batch"]
        require(t["cpu"] == 2*(i+1) and t["fault"] is None and raw["start"] <= start < end <= raw["end"]
                and t["inspections"][-1]["request"] == 200_000, "invalid private timing")
    elapsed = max(t["batch"][1] for t in r["traces"]) - min(t["batch"][0] for t in r["traces"])
    require(r["p99"] is None if case["mode"] == "none" else type(r["p99"]) is int and r["p99"] > 0,
            "wrong private latency")
    return dict(case=case, rate=r["calls"] * 1e9 / elapsed, p99=r["p99"], calls=r["calls"], elapsed=elapsed)


def checked_rows(root, probes, plan, raw):
    cases = jobs(plan, raw["arm"])
    if cases[0]["app"] == "private-inc":
        cal = probes["session"]["cal"][:cases[0]["workers"]]
        check = invoke([root/"verify-private"], [cal, raw["data"]["traces"]])
        require(not check["code"] and not check["error"], check["error"])
        return [short_row(raw, cases[0])]
    rows = raw["data"]
    require([r["case"] for r in rows] == cases, "wrong STAMP cases or order")
    binary = root/build_name(plan, raw["arm"])/plan["layout"]/"stm-bench"
    check = invoke([binary, "stamp", "verify"], [dict(probes=probes, cases=cases, rows=rows)])
    require(not check["code"] and not check["error"], check["error"])
    previous = raw["start"]
    for row in rows:
        case, c, d = row["case"], row["counts"], row["details"]
        if case["engine"] == "ss-grouped":
            schedule.check_backend(row)
        require(row["sources"] == ["hpet", "hpet"] and c["units"] > 0 and c["rounds"] > 0 and c["calls"] > 0
                and d["units_per_round"] == UNITS[case["app"]][case["variant"]]
                and re.fullmatch("[0-9a-f]{64}", d["input_sha256"]), "invalid STAMP data")
        starts, ends = zip(*(t["batch"] for t in row["traces"]))
        require(previous <= min(starts) and max(ends) <= raw["end"] and max(ends)-min(starts) >= PROBE_NS,
                "invalid timing window")
        previous = max(ends)
        for w in row["workers"]:
            k = w["counts"]
            require(k["retried"] + 7*k["limits"] <= k["conflicts"] <= 7*k["retried"] + k["limits"]
                    and k["round_ns"] + k["reset_ns"] <= w["elapsed_ns"] <= PROBE_NS, "bad worker counts")
        latency(row, plan["mode"] == "request")
        del row["traces"]
    return rows


def collect(root, out, stage):
    require(os.sched_getaffinity(0) == {0}, "start the controller on CPU 0")
    out.mkdir(parents=True)
    begin = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    before = hx90_snapshot.snapshot(clocksource="hpet")
    require(before["ok"], before["errors"])
    builds = releases(root)
    runner.seal(out/"start.gz", dict(before=before, builds=builds, stage=stage, begin=begin))
    try:
        for i, plan in enumerate(plans(stage)):
            if i % 12 == 0:
                print(stage, i, plan["layout"], plan["mode"], plan["seed"], flush=True)
                runner.BINARY = root/"pair"/plan["layout"]/"stm-bench"
                probes = runner.invoke("preflight")
                require(probes["session"]["before"]["source"] == "hpet", "wrong reference clock")
                runner.seal(out/f"cal-{i}.gz", probes)
            for trial in range(3):
                records = []
                for arm in plan["order"]:
                    raw = launch(root, builds, probes, plan, arm)
                    records.append(raw)
                    if raw["code"] or raw["error"]:
                        break
                block = dict(plan=plan, records=records, calibration=sha(packed(probes)))
                if not raw["code"] and not raw["error"]:
                    runner.seal(out/f"block-{i}.gz", block)
                    break
                runner.seal(out/f"rejected-{i}-{trial}.gz", block)
                require(retryable(raw) and trial < 2, raw["error"])
    finally:
        after = hx90_snapshot.snapshot(clocksource="hpet")
        runner.seal(out/"end.gz", dict(after=after, finish=time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)))
        require(after["ok"], after["errors"])


def verify(root, out):
    start = runner.read(out/"start.gz")
    stage, builds = start["stage"], releases(root)
    end = runner.read(out/"end.gz")
    before, after = start["before"], end["after"]
    dynamic = {"interrupts", "softirqs", "tctl_millidegrees_c", "swap_pages", "utc"}
    fixed = {k: v for k, v in before.items() if k not in dynamic}
    require(start["builds"] == builds and before["ok"] and after["ok"] and before["clocksource"] == "hpet"
            and fixed == {k: v for k, v in after.items() if k not in dynamic}, "environment or program changed")
    blocks, seen = [], {}
    previous = start["begin"]
    expected = {"start.gz", "end.gz"}
    for i, plan in enumerate(plans(stage)):
        if i % 12 == 0:
            expected.add(f"cal-{i}.gz")
            probes = runner.read(out/f"cal-{i}.gz")
            if not i:
                environment = runner.environment(probes)
                clock = probes["session"]["before"]
            require(runner.environment(probes) == environment and probes["session"]["before"] == clock,
                    "hardware or clock changed")
            # Private-only blocks must also replay the whole calibration session.
            binary = root/"pair"/plan["layout"]/"stm-bench"
            result = invoke([binary, "stamp", "verify"], [dict(probes=probes, cases=[], rows=[])])
            require(not result["code"] and not result["error"], result["error"])
        calibration = sha(packed(probes))
        for trial in range(2):
            file = out/f"rejected-{i}-{trial}.gz"
            if not file.exists():
                break
            expected.add(file.name)
            rejected = runner.read(file)
            require(rejected["calibration"] == calibration, "unexpected rejection")
            previous = check_block(rejected, plan, builds, previous, rejected=True)
        expected.add(f"block-{i}.gz")
        block = runner.read(out/f"block-{i}.gz")
        require(block["calibration"] == calibration, "changed calibration")
        previous = check_block(block, plan, builds, previous)
        for raw in block["records"]:
            raw["data"] = checked_rows(root, probes, plan, raw)
            for row in raw["data"]:
                check_input(seen, row)
        blocks.append(block)
    require(previous <= end["finish"] and set(p.name for p in out.glob("*.gz")) == expected,
            "unexpected block or calibration")
    print(stage, len(blocks), "verified blocks", flush=True)
    return dict(stage=stage, builds=builds, blocks=blocks, environment=environment,
                start=before["utc"], end=after["utc"], machine=sha(packed(fixed)),
                begin=start["begin"], finish=end["finish"], clock=sha(packed(clock)),
                prior_warning=probes["prior_warning"],
                swapped={k: after["swap_pages"][k]-v for k, v in before["swap_pages"].items()},
                rejected=len(list(out.glob("rejected-*.gz"))))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("collect", "verify"))
    parser.add_argument("stage", choices=SEEDS)
    parser.add_argument("build", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    lock = os.open(ROOT, os.O_DIRECTORY)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    out = args.output/args.stage
    if args.action == "collect":
        collect(args.build, out, args.stage)
    data = verify(args.build, out)
    require(data["stage"] == args.stage, "wrong stage")
    portable = args.output/"portable"
    portable.mkdir(exist_ok=True)
    runner.seal(portable/f"{args.stage}.json.gz", data, limit=30_000_000)
