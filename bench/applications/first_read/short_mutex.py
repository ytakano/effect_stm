"""Pair SS-STM with one blocking mutex on three fixed seven-worker workloads."""
import argparse
from contextlib import chdir
import gzip
from itertools import product
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
import time

from bench.stamp import paired, runner
from ..optimization import environment
from ..records import decode, digest, encode, file_hash, fixed, integer, require, seal, unseal
from ..runner import environment as snapshot, source
from . import calls, design, observe, series, tables
from .stamp_mutex import ARMS


HERE = Path(__file__).resolve().parent
BUILD = "ss_search.build.json"
EXTERNS = ("anyhow", "rustix", "serde", "serde_json", "stm", "stm_backends",
           "stm_bench_clock", "stm_workloads")
WORKS = ("hot-inc", "private-inc", "read8")
BLOCKS = 12
N = 7
TOTAL = N * observe.CALLS


def inputs(base, source):
    info = calls.verified(base/"normal", "isolated")
    with chdir(source):
        require(paired.source_digest() == info["build"]["source_sha256"], "wrong isolated source")
    example = source/"crates/stm-bench/examples/ss_search"
    patch = HERE/"short_mutex.patch"
    original = subprocess.check_output(["patch", "-s", "--batch", "--fuzz=0", "-R", "-o", "-",
                                        example/"short.rs", patch])
    modules = {p.name: file_hash(p) for p in example.glob("*.rs")}
    require(dict(modules, **{"short.rs": runner.sha(original)}) == info["meta"]["rust"]
            and file_hash(example.with_suffix(".rs")) == info["meta"]["example"], "wrong short source")
    require(subprocess.check_output(["rustc", "+stable", "-Vv"]) == (base/"rustc.txt").read_bytes(),
            "different rustc")
    linked = decode((base/"ss_search.json").read_bytes())
    libs = {}
    for name in EXTERNS:
        lib, = (base/"build/release/deps").glob(f"lib{name}-*.rlib")
        libs[name] = file_hash(lib)
        require(libs[name] in linked["inputs"], f"wrong isolated {name}")
    return dict(base=info["build"], source=modules["short.rs"], patch=file_hash(patch),
                linker=file_hash(HERE/"link.py"), libraries=libs)


def check_build(build):
    observe._ordered(build["base"])
    link = build["link"]
    require(build["linker"] == file_hash(HERE/"link.py") and build["patch"] == file_hash(HERE/"short_mutex.patch")
            and series.sha256(build["source"]) and series.sha256(build["base"]["source_sha256"])
            and set(build["libraries"]) == set(EXTERNS) and all(map(series.sha256, link["inputs"]))
            and set(build["libraries"].values()) <= set(link["inputs"])
            and set(link["outputs"]) == set(design.LAYOUTS) and all(map(series.sha256, link["outputs"].values()))
            and len(set(link["outputs"].values())) == len(design.LAYOUTS), "wrong short build")


def identity(root):
    build = unseal(decode((root/BUILD).read_bytes()))
    check_build(build)
    require(build["link"] == decode((root/"ss_search.json").read_bytes())
            and build["linker"] == file_hash(root/"cc")
            and build["link"]["outputs"]["normal"] == file_hash(root/"build/ss_search"), "changed release")
    for layout, sha in build["link"]["outputs"].items():
        require(file_hash(root/layout/"bin/ordered/ss_search") == sha, "changed short binary")
    return build


def compile_short(root, base, source):
    require(not root.is_relative_to(base), "keep the isolated release intact")
    before = inputs(base, source)
    root.mkdir(parents=True)
    (root/"build").mkdir()
    shutil.copyfile(HERE/"link.py", root/"cc")
    (root/"cc").chmod(0o755)
    deps = base/"build/release/deps"
    cmd = ["rustc", "+stable", "--edition=2024", "-O", "--cfg", 'feature="first-study"',
           "-L", f"dependency={deps}", source/"crates/stm-bench/examples/ss_search.rs"]
    for name in EXTERNS:
        lib, = deps.glob(f"lib{name}-*.rlib")
        cmd += ["--extern", f"{name}={lib}"]
    test = root/"build/test_short"
    subprocess.run([*cmd, "--test", "-o", test], check=True)
    subprocess.run([test], check=True)
    subprocess.run([*cmd, "-C", f"linker={root/'cc'}", "-o", root/"build/ss_search"], check=True)
    require(before == inputs(base, source), "short inputs changed")
    build = dict(before, link=decode((root/"ss_search.json").read_bytes()))
    (root/BUILD).write_text(encode(seal(build)) + "\n")
    identity(root)


def plans():
    labels = dict(zip(design.ARMS["isolated"], ARMS, strict=True))
    for b in range(BLOCKS):
        for j, k in product(range(len(WORKS)), range(len(design.LAYOUTS))):
            work, layout = (j+b) % len(WORKS), (k+b) % len(design.LAYOUTS)
            order = [labels[a] for a in design.arms_order("isolated", b, work+layout)]
            yield dict(block=b+1, layout=design.LAYOUTS[layout], work=WORKS[work], order=order)


def child_env(arm=None):
    env = os.environ.copy()
    env.pop("FIRST_PERF_DIR", None)
    env.pop("EFFECT_STM_TRIAL", None)
    if arm and arm != "mutex":
        env["EFFECT_STM_TRIAL"] = arm
    return env


def launch(binary, work, arm, raw):
    cmd = [binary, "short", work, str(N), "mutex" if arm == "mutex" else "ss", "none"]
    raw["sources"] = [source()]
    require(raw["sources"] == ["hpet"], "wrong initial clocksource")
    raw["start"] = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    try:
        child = subprocess.run(cmd, capture_output=True, pass_fds=runner.PASS_FDS,
                               env=child_env(arm), timeout=observe.LIMITS["seconds"])
    finally:
        raw["end"] = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        raw["sources"].append(source())
    raw.update(code=child.returncode, error=child.stderr.decode(errors="replace"))
    try:
        raw["data"] = decode(child.stdout) if child.stdout else None
    except ValueError:
        raw["stdout"] = child.stdout.decode(errors="replace")
        raise


def check(raw, work, arm, base):
    """Check all counters and final values before classifying a clock failure."""
    require(raw["sources"] == ["hpet", "hpet"], "clocksource changed")
    row = raw["data"]
    if row is None:
        observe._exit(raw, short=True)
        raise ValueError("missing result")
    mutex = arm == "mutex"
    if mutex:
        require(row["trial"] is row["effective_trial"] is None and row["reuse"] == "off"
                and row["build_reuse"] == base["reuse"] and row["reuse_min"] == base["reuse_min"],
                "unexpected mutex trial")
    else:
        observe._trial(row, arm, True, base)
    records = row["records"]
    require(row["work"] == work and row["workers"] == len(records) == N
            and row["engine"] == ("mutex" if mutex else observe.ENGINES["ss"])
            and row["effective_ordered"] is (not mutex) and row["effective_reread"] is False
            and all(row[k] is base[k] for k in ("reread", *observe.schedule.READ_FEATURES))
            and row["index"] == base["index"] and row["latency"] is False and row["p99_ns"] is None
            and integer(row["calls"]) and row["calls"] == TOTAL, "wrong short case or build")
    values = list(range(1024)) if work == "read8" else [0] * 1024
    for i, w in enumerate(records):
        require(all(integer(w[k]) for k in ("cpu", "start", "end", "done", "attempts", "conflicts"))
                and w["cpu"] == observe.CPUS[i] == w["trace"]["cpu"]
                and raw["start"] <= w["start"] < w["end"] <= raw["end"]
                and w["trace"]["batch"] == [w["start"], w["end"]], "foreign worker or interval")
        done, attempts, conflicts = w["done"], w["attempts"], w["conflicts"]
        if mutex or work != "hot-inc":
            require(done == observe.CALLS and conflicts == 0, "unexpected conflict")
        if mutex:
            require(attempts == 0, "mutex recorded STM attempts")
        else:
            require(done <= observe.CALLS and attempts == done + conflicts <= 8*observe.CALLS
                    and conflicts >= 8*(observe.CALLS-done), "wrong short attempts")
        if work != "read8":
            values[0 if work == "hot-inc" else 16*i] += done
    done = sum(w["done"] for w in records)
    require(integer(row["done"]) and row["done"] == done and row["final_values"] == values
            and all(map(integer, row["final_values"])), "wrong final state")
    observe._exit(raw, short=True)
    elapsed = max(w["end"] for w in records) - min(w["start"] for w in records)
    overlap = min(w["end"] for w in records) - max(w["start"] for w in records)
    require(integer(row["elapsed_ns"]) and row["elapsed_ns"] == elapsed and 0 < overlap <= elapsed
            and done > 0, "invalid duration, overlap or success count")
    conflicts = sum(w["conflicts"] for w in records)
    attempts = sum(w["attempts"] for w in records)
    return dict(rate=done*1e9/elapsed, done=done, success_fraction=done/TOTAL, overlap_fraction=overlap/elapsed,
                conflict_fraction=conflicts/attempts if attempts else None,
                limit_fraction=None if mutex else (TOTAL-done)/TOTAL)


def summarize(table):
    rows = []
    pairs = [(a, b) for i, a in enumerate(ARMS[:2]) for b in ARMS[i+1:]]
    for layout, work, (left, right) in product(design.LAYOUTS, WORKS, pairs):
        row = dict(layout=layout, work=work, workers=N, left=left, right=right, n=BLOCKS)
        blocks = [table[layout, work, b+1] for b in range(BLOCKS)]
        ratios = [d[right]["rate"]/d[left]["rate"] for d in blocks]
        tables._estimate(row, "speed", ratios)
        row["speed_wins"] = sum(x > 1 for x in ratios)
        for side, arm in (("left", left), ("right", right)):
            for key in ("rate", "success_fraction", "limit_fraction", "conflict_fraction", "overlap_fraction"):
                values = [d[arm][key] for d in blocks]
                row[f"{side}_{key}"] = median(values) if values[0] is not None else None
            row[f"{side}_conflict_blocks"] = (None if arm == "mutex" else
                                              sum(d[arm]["conflict_fraction"] > 0 for d in blocks))
        delta = median(d[right]["done"]-d[left]["done"] for d in blocks)
        row.update(success_delta=delta/TOTAL, limit_delta=None if left == "mutex" else -delta/TOTAL)
        rows.append(row)
    return tables.csv_bytes(rows)


def walk(build, exchange, root=None):
    table, intervals = {}, []
    for i, plan in enumerate(plans()):
        layout, work = plan["layout"], plan["work"]
        binary = root/layout/"bin/ordered/ss_search" if root else None
        for retry in range(10):
            block = {}
            for arm in plan["order"]:
                raw = exchange(i, retry, arm, work, binary)
                start, end = raw["start"], raw["end"]
                require(integer(start) and integer(end) and start < end < 2**64
                        and (not intervals or intervals[-1][1] <= start), "wrong process order")
                intervals.append((start, end))
                try:
                    block[arm] = check(raw, work, arm, build["base"])
                except observe.ClockError:
                    rejected = True
                else:
                    rejected = False
                if binary and raw["data"] is not None:
                    result = subprocess.run([binary, "verify"], input=runner.packed(raw["data"])+b"\n",
                                            env=child_env(), capture_output=True, pass_fds=runner.PASS_FDS,
                                            timeout=observe.LIMITS["seconds"])
                    expected = (1, b"", raw["error"].encode()) if rejected else (0, b"ok\n", b"")
                    require((result.returncode, result.stdout, result.stderr) == expected,
                            f"invalid Rust replay {result.stderr[:512]!r}")
                if rejected:
                    break
            else:
                table[layout, work, plan["block"]] = block
                break
        else:
            raise RuntimeError("persistent clock failures")
    return summarize(table), intervals


def reduced(raw):
    if raw["data"] is None:
        return raw
    records = []
    for worker in raw["data"]["records"]:
        w = worker.copy()
        del w["calibration"]
        w["trace"] = {k: w["trace"][k] for k in ("cpu", "batch")}
        records.append(w)
    return dict(raw, data=dict(raw["data"], records=records))


def evidence(before, after, intervals):
    summary = environment.summary("short-mutex", "short", BLOCKS, fixed(before), [(before, after)], intervals)
    summary["boot"] = digest(summary["boot"])
    return summary


def collect(directory, root):
    require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
    require("FIRST_PERF_DIR" not in os.environ and "EFFECT_STM_TRIAL" not in os.environ, "unset trial flags")
    directory.mkdir(parents=True)
    build, before, samples = identity(root), snapshot(), []
    fixed(before)
    runner.seal(directory/"before.gz", before)
    controller = file_hash(__file__)

    def exchange(i, retry, arm, work, binary):
        sha = build["link"]["outputs"][binary.parents[2].name]
        require(file_hash(binary) == sha, "binary changed")
        label = [i, retry, arm]
        path = directory/f"sample-{len(samples):04}.gz"
        raw = {}
        try:
            launch(binary, work, arm, raw)
        except Exception as error:
            runner.seal(path, dict(id=label, failure=repr(error), raw=raw))
            raise
        runner.seal(path, dict(id=label, raw=raw))
        require(file_hash(binary) == sha, "binary changed")
        samples.append(dict(id=label, sha256=file_hash(path), raw=reduced(raw)))
        if len(samples) % 36 == 0:
            print(len(samples), "processes recorded", flush=True)
        return raw

    try:
        summary, intervals = walk(build, exchange, root)
    finally:
        after = snapshot()
        runner.seal(directory/"after.gz", after)
    require(identity(root) == build and controller == file_hash(__file__), "release or controller changed")
    data = seal(dict(build=build, schedule=digest(list(plans())), controller=controller, samples=samples,
                     environment=evidence(before, after, intervals), before=digest(before), after=digest(after)))
    runner.publish(directory/"samples.json.gz", gzip.compress(runner.packed(data), mtime=0))
    runner.publish(directory/"comparisons.csv", summary)


def verify(directory, root=None):
    data = unseal(decode(gzip.decompress((directory/"samples.json.gz").read_bytes())))
    build, samples = data["build"], iter(enumerate(data["samples"]))
    check_build(build)
    require(data["schedule"] == digest(list(plans())) and series.sha256(data["controller"]),
            "different short schedule")
    if root:
        require(build == identity(root), "wrong release")
        require(len(list(directory.glob("sample-*.gz"))) == len(data["samples"]), "wrong sample count")

    def exchange(i, retry, arm, work, binary):
        index, item = next(samples, (None, None))
        require(item and item["id"] == [i, retry, arm] and series.sha256(item["sha256"]), "wrong sample")
        if not binary:
            return item["raw"]
        path = directory/f"sample-{index:04}.gz"
        record = runner.read(path)
        require(file_hash(path) == item["sha256"] and record["id"] == item["id"]
                and encode(reduced(record["raw"])) == encode(item["raw"]), "wrong raw sample")
        return record["raw"]

    summary, intervals = walk(build, exchange, root)
    env = data["environment"]
    require(next(samples, None) is None and env["comparison"] == "short-mutex" and env["suite"] == "short"
            and env["processes"] == len(intervals) and env["pairs"] == BLOCKS and env["clocksource"] == "hpet"
            and env["worker_cpus"] == environment.hx90.WORKERS and series.sha256(env["boot"]),
            "invalid short evidence")
    if root:
        before, after = (runner.read(directory/name) for name in ("before.gz", "after.gz"))
        require(data["before"] == digest(before) and data["after"] == digest(after)
                and evidence(before, after, intervals) == env and identity(root) == build, "wrong environment")
    require(summary == (directory/"comparisons.csv").read_bytes(), "different short summary")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(required=True, dest="operation")
    for name in ("build", "collect", "verify"):
        command = commands.add_parser(name)
        command.add_argument("directory", type=Path)
        if name == "build":
            command.add_argument("--base", type=Path, required=True)
            command.add_argument("--source", type=Path, required=True)
        else:
            command.add_argument("--release", type=Path, required=name == "collect")
    args = cli.parse_args()
    if args.operation == "build":
        compile_short(args.directory.resolve(), args.base.resolve(), args.source.resolve())
        return
    if args.operation == "collect":
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            collect(args.directory, args.release.resolve())
    verify(args.directory, args.release)


if __name__ == "__main__":
    main()
