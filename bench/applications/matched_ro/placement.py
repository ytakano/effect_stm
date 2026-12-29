"""Pair ordered and matched-ro on private-inc at controlled code positions."""
import argparse
import gzip
import os
from pathlib import Path
from statistics import median
import subprocess

from bench.stamp import runner
from ..first_read import observe, series, short_mutex as short, tables
from ..optimization import environment
from ..records import decode, digest, encode, file_hash, fixed, integer, require, seal, unseal
from ..runner import environment as snapshot
from . import layout

WORK = "private-inc"
STUDY = "matched-ro-placement"
BLOCKS = short.BLOCKS
# Each denominator is elapsed wall time, including time off CPU.
METRICS = {"": short.TOTAL, "worker_": observe.CALLS,
           **{f"cpu{cpu}_": observe.CALLS for cpu in observe.CPUS}}


def plans():
    """Each adjacent pair of blocks reverses both layout and arm order."""
    names = list(layout.DESIGN)
    for b in range(BLOCKS):
        turn = b // 2
        shift = turn * len(names) // (BLOCKS // 2)
        order = range(len(names))
        for i, index in enumerate(order[::-1] if b % 2 else order):
            first = (index + turn + b) % 2
            yield dict(block=b+1, position=i+1, layout=names[(index + shift) % len(names)],
                       order=list(layout.ARMS[::-1] if first else layout.ARMS))


def durations(data):
    times = {f"cpu{r['cpu']}_": r["end"] - r["start"] for r in data["records"]}
    return {"": data["elapsed_ns"], "worker_": median(times.values()), **times}


def compare(fields, pairs, labels, blocks=None):
    summary = dict(fields, n=BLOCKS)
    for metric, requests in METRICS.items():
        speeds = []
        for i, (left, right) in enumerate(pairs):
            speeds.append(left[metric] / right[metric])
            if blocks is not None:
                for label, side in zip(labels, (left, right), strict=True):
                    blocks[i][label + metric + "ns"] = side[metric]
                    blocks[i][label + metric + "rate"] = requests * 1e9 / side[metric]
                blocks[i][metric + "speed"] = speeds[-1]
        for label, side in zip(labels, zip(*pairs, strict=True), strict=True):
            summary[label + metric + "rate"] = median(requests * 1e9 / d[metric] for d in side)
        tables._estimate(summary, metric + "speed", speeds)
        summary[metric + "speed_wins"] = sum(a[metric] > b[metric] for a, b in pairs)
    return summary


def reports(results):
    comparisons, blocks, contrasts = [], [], []
    for name in layout.DESIGN:
        data = [results[name, b+1] for b in range(BLOCKS)]
        rows = [dict(layout=name, block=plan["block"], position=plan["position"],
                     first=plan["order"][0], retry=retry) for plan, retry, _ in data]
        pairs = [tuple(times[a] for a in layout.ARMS) for _, _, times in data]
        comparisons.append(compare(dict(layout=name), pairs, ("ordered_", "matched_ro_"), rows))
        blocks.extend(rows)
    # In these pairs a single pair of function offsets is exchanged between arms.
    for name in layout.DESIGN:
        source, _, kind = name.partition("-")
        if kind not in layout.KINDS:
            continue
        base = source + "-base"
        for arm in layout.ARMS:
            pairs = [(results[base, b+1][2][arm], results[name, b+1][2][arm]) for b in range(BLOCKS)]
            fields = dict(base=base, layout=name, moved=kind, measured=arm)
            contrasts.append(compare(fields, pairs, ("before_", "after_")))
    return {"comparisons.csv": tables.csv_bytes(comparisons), "blocks.csv": tables.csv_bytes(blocks),
            "contrasts.csv": tables.csv_bytes(contrasts)}


def walk(build, exchange, root=None):
    results, intervals = {}, []
    for plan in plans():
        name = plan["layout"]
        binary = layout.binary(root, name) if root else None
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
                    short.check(raw, WORK, arm, build["original"]["base"])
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
                results[name, plan["block"]] = plan, retry, times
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
    controller, build, samples = file_hash(__file__), layout.identity(root), []
    before = snapshot()
    fixed(before)
    runner.seal(directory/"before.gz", before)

    def exchange(label, binary):
        sha = layout.expected_hash(build, label[1])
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
        tables_out, intervals = walk(build, exchange, root)
    finally:
        after = snapshot()
        runner.seal(directory/"after.gz", after)
    require(encode(layout.identity(root)) == encode(build) and controller == file_hash(__file__),
            "release or controller changed")
    data = seal(dict(build=build, schedule=digest(list(plans())), controller=controller, samples=samples,
                     environment=evidence(before, after, intervals), before=digest(before), after=digest(after)))
    runner.publish(directory/"samples.json.gz", gzip.compress(runner.packed(data), mtime=0))
    for name, body in tables_out.items():
        runner.publish(directory/name, body)


def verify(directory, root=None):
    data = unseal(decode(gzip.decompress((directory/"samples.json.gz").read_bytes())))
    build, samples = data["build"], iter(enumerate(data["samples"]))
    layout.check_build(build)
    require(data["schedule"] == digest(list(plans()))
            and all(series.sha256(data[k]) for k in ("controller", "before", "after")), "wrong schedule or hashes")
    if root:
        require(encode(build) == encode(layout.identity(root)), "wrong release")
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

    tables_out, intervals = walk(build, exchange, root)
    env = data["environment"]
    require(next(samples, None) is None and env["comparison"] == STUDY and env["suite"] == "short"
            and env["processes"] == len(intervals) and env["pairs"] == BLOCKS and env["clocksource"] == "hpet"
            and env["windows"] == 1 and env["worker_cpus"] == environment.hx90.WORKERS and series.sha256(env["boot"])
            and all(integer(env[k]) for k in ("pswpin", "pswpout", "worker_device_irqs", "worker_other_irqs",
                                              "worker_softirqs")), "invalid placement evidence")
    if root:
        before, after = (runner.read(directory/name) for name in ("before.gz", "after.gz"))
        require(data["before"] == digest(before) and data["after"] == digest(after)
                and encode(evidence(before, after, intervals)) == encode(env)
                and encode(layout.identity(root)) == encode(build), "wrong environment or release")
    for name, body in tables_out.items():
        require(body == (directory/name).read_bytes(), f"different {name}")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(required=True, dest="operation")
    for name in ("collect", "verify"):
        command = commands.add_parser(name)
        command.add_argument("directory", type=Path)
        command.add_argument("--release", type=Path, required=name == "collect")
    args = cli.parse_args()
    root = args.release.resolve() if args.release else None
    if args.operation == "collect":
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            collect(args.directory, root)
    verify(args.directory, root)


if __name__ == "__main__":
    main()
