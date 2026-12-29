"""Measure timing and PMU costs on the archived short-mutex release."""
import argparse
import gzip
from itertools import product
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time

from bench.stamp import runner
from ..first_read import design, observe, pmu, series, short_mutex, tables
from ..optimization import environment
from ..records import decode, digest, encode, file_hash, fixed, integer, require, seal, unseal
from ..runner import environment as snapshot, source


CASES = (("private-inc", 1), ("read8", 1), ("private-inc", 7))
ARMS = design.ARMS["isolated"]
PAIRS = [(ARMS[0], arm) for arm in ARMS[1:]] + [("matched", "matched-ro")]
BLOCKS = 12
BINARY = "bin/ordered/ss_search"


def original():
    path = short_mutex.HERE/"data/short-mutex/samples.json.gz"
    build = unseal(decode(gzip.decompress(path.read_bytes())))["build"]
    short_mutex.check_build(build)
    return build


def plans():
    for b in range(BLOCKS):
        for i, j in product(range(len(CASES)), range(len(design.LAYOUTS))):
            w, k = (b+i) % len(CASES), (b+j) % len(design.LAYOUTS)
            passes = ["timing", "pmu"]
            if (b+w+k) % 2:
                passes.reverse()
            yield dict(block=b+1, layout=design.LAYOUTS[k], work=CASES[w][0], workers=CASES[w][1], passes=passes,
                       order=design.arms_order("isolated", b, w+k))


def summarize(table):
    rows = []
    for layout, (work, n), (left, right), metric in product(
            design.LAYOUTS, CASES, PAIRS, ("rate", *pmu.EVENTS)):
        blocks = [table[layout, work, n, b+1] for b in range(BLOCKS)]
        a, z = ([d[arm][metric] for d in blocks] for arm in (left, right))
        deltas = [y-x for x, y in zip(a, z)]
        scope = "wall" if metric == "rate" else "worker-loop" if n == 1 else "process"
        row = dict(layout=layout, work=work, workers=n, scope=scope, left=left, right=right, metric=metric,
                   n=BLOCKS, left_median=median(a), right_median=median(z),
                   wins=sum(d > 0 if metric == "rate" else d < 0 for d in deltas))
        tables._estimate(row, "delta", deltas)
        # Zero misses are valid. Never silently omit a pair to obtain a ratio.
        if all(a):
            tables._estimate(row, "ratio", [y/x for x, y in zip(a, z)])
        else:
            row.update(ratio=None, ratio_low=None, ratio_high=None)
        rows.append(row)
    return tables.csv_bytes(rows)


def process_pmu(root, spec, arm):
    """Count user events for the entire process, including setup and all threads."""
    require(spec == dict(suite="short", work="private-inc", workers=7, engine="ss", mode="none"),
            "wrong process PMU case")
    events = "{" + ",".join(name + ":u" for name in pmu.EVENTS) + "}:D"
    with tempfile.TemporaryDirectory() as directory:
        # Keep perf output separate from ss_search clock diagnostics.
        output = Path(directory)/"stat"
        cmd = ["perf", "stat", "--no-scale", "-x", ";", "-e", events, "-o", output, "--",
               root/BINARY, "short", "private-inc", "7", "ss", "none"]
        start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        child = subprocess.run(cmd, capture_output=True, pass_fds=runner.PASS_FDS, timeout=15,
                               env=dict(short_mutex.child_env(arm), LC_ALL="C"))
        end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        return dict(start=start, end=end, code=child.returncode, error=child.stderr.decode(),
                    data=decode(child.stdout) if child.stdout else None, perf=output.read_text())


def duration(data, raw, spec, arm, base):
    observe._trial(data, arm, True, base)
    n, records = spec["workers"], data["records"]
    require(data["work"] == spec["work"] and data["engine"] == observe.ENGINES["ss"]
            and integer(data["workers"]) and data["workers"] == n == len(records) and data["latency"] is False
            and data["p99_ns"] is None and data["index"] == base["index"]
            and all(data[k] is base[k] for k in ("reread", *observe.schedule.READ_FEATURES))
            and data["effective_reread"] is False and data["effective_ordered"] is True,
            "wrong short case")
    values = list(range(1024)) if spec["work"] == "read8" else [0]*1024
    for i, worker in enumerate(records):
        start, end = worker["start"], worker["end"]
        require(integer(start) and integer(end) and raw["start"] <= start < end <= raw["end"]
                and worker["cpu"] == worker["trace"]["cpu"] == observe.CPUS[i]
                and worker["trace"]["batch"] == [start, end], "wrong worker or interval")
        require(all(integer(worker[k]) for k in ("done", "attempts", "conflicts"))
                and worker["done"] == worker["attempts"] == observe.CALLS and not worker["conflicts"],
                "wrong worker counts")
        if spec["work"] == "private-inc":
            values[16*i] = observe.CALLS
    elapsed = max(w["end"] for w in records) - min(w["start"] for w in records)
    overlap = min(w["end"] for w in records) - max(w["start"] for w in records)
    require(all(integer(data[k]) and data[k] == n*observe.CALLS for k in ("calls", "done"))
            and integer(data["elapsed_ns"]) and data["elapsed_ns"] == elapsed and overlap > 0
            and data["final_values"] == values and all(map(integer, data["final_values"])),
            "invalid counts, duration or final state")
    return elapsed


def check(driver, root, spec, arm, base, raw):
    """Replay compact records offline and recheck full clock traces when available."""
    require(raw["sources"] == ["hpet", "hpet"], "wrong clocksource")
    data, error = raw["data"], raw["error"]
    counted = driver is pmu
    require(("perf" in raw) == counted, "wrong pass")
    gated = counted and spec["workers"] == 1
    if gated:
        prefix = pmu.DISABLED if data is None else pmu.BARRIERS
        require(error.startswith(prefix), f"missing perf barriers {error[:512]}")
        error = error.removeprefix(prefix)
    if data is not None:
        elapsed = duration(data, raw, spec, arm, base)
        calls = data["done"]
        if counted:
            counts, _ = pmu._counts(raw["perf"])
            result = {name: value/calls for name, value in counts.items()}
        else:
            result = {"rate": calls*1e9/elapsed}
    try:
        if root:
            (pmu if gated else observe).check(root, spec, arm, None, base, raw)
        else:
            observe._exit(dict(raw, error=error), short=True)
    except observe.ClockError:
        if root and data is not None:
            replay = subprocess.run([root/BINARY, "verify"], input=runner.packed(data)+b"\n",
                                    capture_output=True, pass_fds=runner.PASS_FDS,
                                    timeout=observe.LIMITS["seconds"])
            require((replay.returncode, replay.stdout, replay.stderr) == (1, b"", error.encode()),
                    "clock rejection did not replay")
        raise
    require(data is not None, "missing measurement")
    return result


def walk(build, exchange, root=None):
    intervals, table = [], {}
    for plan in plans():
        layout, work, n = plan["layout"], plan["work"], plan["workers"]
        spec = dict(suite="short", work=work, workers=n, engine="ss", mode="none")
        location = root/layout if root else None
        for retry in range(10):
            block = {arm: {} for arm in ARMS}
            for mode, arm in product(plan["passes"], plan["order"]):
                driver = pmu if mode == "pmu" else observe
                label = dict(block=plan["block"], layout=layout, work=work, workers=n, mode=mode, arm=arm,
                             retry=retry, binary=build["link"]["outputs"][layout])
                raw = exchange(label, location, driver, spec)
                start, end = raw["start"], raw["end"]
                require(integer(start) and integer(end) and start < end < 2**64
                        and (not intervals or intervals[-1][1] <= start), "wrong process order")
                intervals.append((start, end))
                try:
                    block[arm].update(check(driver, location, spec, arm, build["base"], raw))
                except observe.ClockError:
                    break
            else:
                table[layout, work, n, plan["block"]] = block
                break
        else:
            raise RuntimeError("persistent clock failures")
    return summarize(table), intervals


def evidence(before, after, intervals):
    env = environment.summary("matched-ro-cost", "short", BLOCKS, fixed(before), [(before, after)], intervals)
    env["boot"] = digest(env["boot"])
    return env


def collect(directory, root):
    require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
    require("FIRST_PERF_DIR" not in os.environ and "EFFECT_STM_TRIAL" not in os.environ, "unset trial flags")
    build = original()
    require(short_mutex.identity(root) == build, "wrong short-mutex release")
    controller = file_hash(__file__)
    perf = subprocess.check_output(["perf", "--version"], text=True).strip()
    directory.mkdir(parents=True)
    before, samples = snapshot(), []
    fixed(before)
    runner.seal(directory/"before.gz", before)

    def exchange(label, location, driver, spec):
        binary = location/BINARY
        require(file_hash(binary) == label["binary"], "changed binary")
        first = source()
        require(first == "hpet", "wrong initial clocksource")
        if driver is pmu and spec["workers"] == 7:
            raw = process_pmu(location, spec, label["arm"])
        else:
            raw = driver.run(location, spec, label["arm"], None)
        raw["sources"] = [first, source()]
        path = directory/f"sample-{len(samples):04}.gz"
        runner.seal(path, dict(id=label, raw=raw))
        require(file_hash(binary) == label["binary"], "changed binary")
        samples.append(dict(id=label, sha256=file_hash(path), raw=short_mutex.reduced(raw)))
        if len(samples) % 48 == 0:
            print(len(samples), "processes recorded", flush=True)
        return raw

    try:
        summary, intervals = walk(build, exchange, root)
    finally:
        after = snapshot()
        runner.seal(directory/"after.gz", after)
    require(short_mutex.identity(root) == build and file_hash(__file__) == controller, "release or script changed")
    data = seal(dict(build=build, controller=controller, perf=perf, schedule=digest(list(plans())),
                     before=digest(before), after=digest(after), environment=evidence(before, after, intervals),
                     samples=samples))
    runner.publish(directory/"samples.json.gz", gzip.compress(runner.packed(data), mtime=0))
    runner.publish(directory/"comparisons.csv", summary)


def verify(directory, root=None):
    data = unseal(decode(gzip.decompress((directory/"samples.json.gz").read_bytes())))
    build, samples = data["build"], iter(enumerate(data["samples"]))
    require(build == original() and data["schedule"] == digest(list(plans()))
            and all(series.sha256(data[k]) for k in ("controller", "before", "after"))
            and data["perf"].startswith("perf version "), "wrong release, schedule or metadata")
    if root:
        require(short_mutex.identity(root) == build, "wrong short-mutex release")
        require(len(list(directory.glob("sample-*.gz"))) == len(data["samples"]), "wrong sample count")

    def exchange(label, location, driver, spec):
        i, item = next(samples, (None, None))
        require(item and encode(item["id"]) == encode(label) and series.sha256(item["sha256"]), "wrong sample")
        if not location:
            return item["raw"]
        path = directory/f"sample-{i:04}.gz"
        record = runner.read(path)
        require(file_hash(path) == item["sha256"] and record["id"] == label
                and encode(short_mutex.reduced(record["raw"])) == encode(item["raw"]), "wrong raw sample")
        return record["raw"]

    summary, intervals = walk(build, exchange, root)
    env = data["environment"]
    require(next(samples, None) is None and env["comparison"] == "matched-ro-cost" and env["suite"] == "short"
            and env["processes"] == len(intervals) and env["pairs"] == BLOCKS and env["clocksource"] == "hpet"
            and env["worker_cpus"] == environment.hx90.WORKERS and series.sha256(env["boot"]),
            "invalid cost evidence")
    if root:
        before, after = (runner.read(directory/name) for name in ("before.gz", "after.gz"))
        require(data["before"] == digest(before) and data["after"] == digest(after)
                and evidence(before, after, intervals) == env and short_mutex.identity(root) == build,
                "wrong environment or release")
    require(summary == (directory/"comparisons.csv").read_bytes(), "different cost summary")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(required=True, dest="operation")
    for name in ("collect", "verify"):
        command = commands.add_parser(name)
        command.add_argument("directory", type=Path)
        command.add_argument("--release", type=Path, required=name == "collect")
    args = cli.parse_args()
    if args.operation == "collect":
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            collect(args.directory, args.release.resolve())
    verify(args.directory, args.release)


if __name__ == "__main__":
    main()
