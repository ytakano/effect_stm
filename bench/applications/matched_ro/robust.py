"""Relink one standalone rustc compilation of the updates example at eleven layouts."""
import argparse
import gzip
from itertools import combinations
import os
from pathlib import Path
from statistics import median
import subprocess

from bench.stamp import runner
from ..optimization import environment
from ..records import decode, digest, encode, file_hash, fixed, integer, require, seal, unseal
from ..runner import environment as snapshot
from . import design, observe, series, short_mutex as short, tables


STUDY = "updates-standalone-private-inc"
WORK = "private-inc"
BLOCKS = 12
ARMS = design.ARMS["updates"]
SEEDS = (*range(1, 9), 17, 43, None)
LAYOUTS = (*design.LAYOUTS, *(f"layout{i}" for i in range(1, 9)))
EXTERNS = ("anyhow", "rustix", "serde", "serde_json", "stm", "stm_backends",
           "stm_bench_clock", "stm_workloads")
EXAMPLE = Path("crates/stm-bench/examples/ss_search.rs")
BINARY = "bin/ordered/ss_search"


def linker():
    # Keep the original input/output hashing and change only the LLD seeds.
    script = Path(__file__).with_name("link.py").read_text()
    loop = "for seed in (17, 43, None):"
    require(script.count(loop) == 1, "unknown link driver")
    return script.replace(loop, f"for seed in {SEEDS}:").encode()


def inputs(base):
    cargo = short.identity(base)
    rustc = subprocess.check_output(["rustc", "+stable", "-Vv"])
    require(rustc == (base/"rustc.txt").read_bytes(), "different rustc")
    linked = decode((base/"ss_search.json").read_bytes())
    deps = base/"build/release/deps"
    libraries, args = {}, ["-L", f"dependency={deps}"]
    for name in EXTERNS:
        lib, = deps.glob(f"lib{name}-*.rlib")
        libraries[name] = file_hash(lib)
        require(libraries[name] in linked["inputs"], f"wrong Cargo library {name}")
        args.extend(["--extern", f"{name}={lib}"])
    return dict(study=STUDY, cargo=cargo, rustc=runner.sha(rustc), libraries=libraries,
                linker=runner.sha(linker())), args


def check_build(build):
    cargo, link = build["cargo"], build["link"]
    short.check_build(cargo)
    outputs = link["outputs"]
    require(build["study"] == STUDY and build["linker"] == runner.sha(linker())
            and series.sha256(build["rustc"]) and set(build["libraries"]) == set(EXTERNS)
            and all(map(series.sha256, link["inputs"]))
            and set(build["libraries"].values()) <= set(link["inputs"])
            and set(outputs) == set(LAYOUTS) and all(map(series.sha256, outputs.values()))
            and len(set(outputs.values())) == len(LAYOUTS), "wrong standalone build")


def identity(root):
    build = unseal(decode((root/"build.json").read_bytes()))
    check_build(build)
    require(build["link"] == decode((root/"ss_search.json").read_bytes())
            and build["linker"] == file_hash(root/"cc")
            and build["link"]["outputs"]["normal"] == file_hash(root/"build/ss_search"),
            "changed standalone release")
    for layout, sha in build["link"]["outputs"].items():
        require(file_hash(root/layout/BINARY) == sha, "changed layout binary")
    return build


def compile_short(root, base):
    require(not root.is_relative_to(base), "keep the Cargo build intact")
    before, args = inputs(base)
    root.mkdir(parents=True)
    (root/"build").mkdir()
    (root/"cc").write_bytes(linker())
    (root/"cc").chmod(0o755)
    subprocess.run(["rustc", "+stable", "--edition=2024", "-O", "--cfg", 'feature="first-study"',
                    *args, EXAMPLE, "-C", f"linker={root/'cc'}", "-o", root/"build/ss_search"], check=True)
    require(inputs(base) == (before, args), "changed Cargo inputs")
    build = dict(before, link=decode((root/"ss_search.json").read_bytes()))
    (root/"build.json").write_text(encode(seal(build))+"\n")
    identity(root)


def plans():
    for b in range(BLOCKS):
        for j in range(len(LAYOUTS)):
            i = (b+j) % len(LAYOUTS)
            yield dict(block=b+1, layout=LAYOUTS[i], order=design.arms_order("updates", b, i))


def durations(data):
    return data["elapsed_ns"], median(w["end"]-w["start"] for w in data["records"])


def reports(results):
    rows = []
    for layout in LAYOUTS:
        blocks = [results[layout, b+1] for b in range(BLOCKS)]
        for left, right in combinations(ARMS, 2):
            row = dict(layout=layout, work=WORK, workers=short.N, left=left, right=right, n=BLOCKS)
            for i, (prefix, calls) in enumerate((("", short.TOTAL), ("worker_", observe.CALLS))):
                for side, arm in (("left", left), ("right", right)):
                    row[side+"_"+prefix+"rate"] = median(calls*1e9/block[arm][i] for block in blocks)
                ratios = [block[left][i]/block[right][i] for block in blocks]
                tables._estimate(row, prefix+"speed", ratios)
                row[prefix+"speed_wins"] = sum(r > 1 for r in ratios)
            rows.append(row)
    return tables.csv_bytes(rows)


def walk(build, exchange, root=None):
    results, intervals = {}, []
    for plan in plans():
        name = plan["layout"]
        binary = root/name/BINARY if root else None
        for retry in range(10):
            times = {}
            for arm in plan["order"]:
                label = [plan["block"], name, retry, arm]
                raw = exchange(label, binary)
                start, end = raw["start"], raw["end"]
                require(integer(start) and integer(end) and start < end < 2**64
                        and (not intervals or intervals[-1][1] <= start), "wrong process order")
                intervals.append((start, end))
                try:
                    short.check(raw, WORK, arm, build["cargo"]["base"])
                except observe.ClockError:
                    rejected = True
                else:
                    rejected = False
                if binary and raw["data"] is not None:
                    result = subprocess.run([binary, "verify"], input=runner.packed(raw["data"])+b"\n",
                                            env=short.child_env(), capture_output=True, pass_fds=runner.PASS_FDS,
                                            timeout=observe.LIMITS["seconds"])
                    expected = (1, b"", raw["error"].encode()) if rejected else (0, b"ok\n", b"")
                    require((result.returncode, result.stdout, result.stderr) == expected,
                            f"invalid Rust replay {result.stderr[:512]!r}")
                if rejected:
                    break
                times[arm] = durations(raw["data"])
            else:
                results[name, plan["block"]] = times
                break
        else:
            raise RuntimeError("persistent clock failures")
    return reports(results), intervals


def evidence(before, after, intervals):
    summary = environment.summary(STUDY, "short", BLOCKS, fixed(before), [(before, after)], intervals)
    summary["boot"] = digest(summary["boot"])
    return summary


def collect(directory, root):
    require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
    require("FIRST_PERF_DIR" not in os.environ and "EFFECT_STM_TRIAL" not in os.environ, "unset trial flags")
    directory.mkdir(parents=True)
    controller, build, samples = file_hash(__file__), identity(root), []
    before = snapshot()
    fixed(before)
    runner.seal(directory/"before.gz", before)

    def exchange(label, binary):
        sha = build["link"]["outputs"][label[1]]
        require(file_hash(binary) == sha, "binary changed")
        path = directory/f"sample-{len(samples):04}.gz"
        raw = {}
        try:
            short.launch(binary, WORK, label[-1], raw)
        except Exception as error:
            runner.seal(path, dict(id=label, failure=repr(error), raw=raw))
            raise
        runner.seal(path, dict(id=label, raw=raw))
        require(file_hash(binary) == sha, "binary changed")
        samples.append(dict(id=label, sha256=file_hash(path), raw=short.reduced(raw)))
        if len(samples) % 48 == 0:
            print(len(samples), "processes recorded", flush=True)
        return raw

    try:
        summary, intervals = walk(build, exchange, root)
    finally:
        after = snapshot()
        runner.seal(directory/"after.gz", after)
    require(encode(identity(root)) == encode(build) and controller == file_hash(__file__),
            "release or controller changed")
    data = seal(dict(build=build, schedule=digest(list(plans())), controller=controller, samples=samples,
                     environment=evidence(before, after, intervals), before=digest(before), after=digest(after)))
    runner.publish(directory/"samples.json.gz", gzip.compress(runner.packed(data), mtime=0))
    runner.publish(directory/"comparisons.csv", summary)


def verify(directory, root=None):
    data = unseal(decode(gzip.decompress((directory/"samples.json.gz").read_bytes())))
    build, samples = data["build"], iter(enumerate(data["samples"]))
    check_build(build)
    require(data["schedule"] == digest(list(plans()))
            and all(series.sha256(data[k]) for k in ("controller", "before", "after")), "wrong schedule or hashes")
    if root:
        require(encode(build) == encode(identity(root)), "wrong release")
        require(len(list(directory.glob("sample-*.gz"))) == len(data["samples"]), "wrong sample count")

    def exchange(label, binary):
        index, item = next(samples, (None, None))
        require(item and encode(item["id"]) == encode(label) and series.sha256(item["sha256"]), "wrong sample")
        if not binary:
            return item["raw"]
        path = directory/f"sample-{index:04}.gz"
        record = runner.read(path)
        require(file_hash(path) == item["sha256"] and encode(record["id"]) == encode(label)
                and encode(short.reduced(record["raw"])) == encode(item["raw"]), "wrong raw sample")
        return record["raw"]

    summary, intervals = walk(build, exchange, root)
    env = data["environment"]
    require(next(samples, None) is None and env["comparison"] == STUDY and env["suite"] == "short"
            and env["processes"] == len(intervals) and env["pairs"] == BLOCKS and env["clocksource"] == "hpet"
            and env["windows"] == 1 and env["worker_cpus"] == environment.hx90.WORKERS and series.sha256(env["boot"])
            and all(integer(env[k]) for k in ("pswpin", "pswpout", "worker_device_irqs", "worker_other_irqs",
                                              "worker_softirqs")), "invalid standalone evidence")
    if root:
        before, after = (runner.read(directory/name) for name in ("before.gz", "after.gz"))
        require(data["before"] == digest(before) and data["after"] == digest(after)
                and encode(evidence(before, after, intervals)) == encode(env)
                and encode(identity(root)) == encode(build), "wrong environment or release")
    require(summary == (directory/"comparisons.csv").read_bytes(), "different comparisons")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(required=True, dest="operation")
    build = commands.add_parser("build")
    build.add_argument("directory", type=Path)
    build.add_argument("--base", type=Path, required=True)
    for name in ("collect", "verify"):
        command = commands.add_parser(name)
        command.add_argument("directory", type=Path)
        command.add_argument("--release", type=Path, required=name == "collect")
    args = cli.parse_args()
    if args.operation == "build":
        compile_short(args.directory.resolve(), args.base.resolve())
        return
    root = args.release.resolve() if args.release else None
    if args.operation == "collect":
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            collect(args.directory, root)
    verify(args.directory, root)


if __name__ == "__main__":
    main()
