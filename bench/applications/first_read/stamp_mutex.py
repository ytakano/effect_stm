"""Compare the isolated SS-STM trials and the STAMP transaction mutex in one executable."""

import argparse
from collections import defaultdict
from contextlib import chdir
import csv
import gzip
import io
import os
from pathlib import Path
import re
from statistics import median
import subprocess
import time

from bench.stamp import paired, runner, schedule
from ..optimization import environment
from ..records import decode, digest, encode, file_hash, fixed, integer, require, seal, unseal
from ..runner import environment as snapshot
from . import batch, design, observe, release, run

ARMS = ("mutex", "ordered", "matched", "matched-ro")
APPS = tuple(dict.fromkeys([
    *((app, v, n) for app, v, engine, n in design.APPS if engine == "ss"),
    *((app, v, n) for v in (1, 0) for n in reversed(schedule.WORKERS) for app in schedule.APPS),
]))
PROBE_NS = 150_000_000
FIELDS = ("layout", "app", "variant", "workers", "arm", "metric", "blocks", "n",
          "mutex", "stm", "median", "low", "high", "wins")
COUNTERS = (*observe.COUNTERS, "eligible", "leaders", "members", "retried", "rounds", "round_ns", "reset_ns")


def plans(blocks):
    require(integer(blocks) and blocks in (4, 12), "invalid block count")
    labels = dict(zip(design.ARMS["isolated"], ARMS, strict=True))
    for b in range(blocks):
        start = b * len(APPS) // blocks
        for offset, mode in enumerate(("none", "all")):
            order = [labels[a] for a in design.arms_order("isolated", b, offset)]
            specs = [dict(suite="stamp", app=app, variant=v, workers=n, engine="ss",
                          seed=b+1, series="probe", mode=mode) for app, v, n in APPS[start:] + APPS[:start]]
            yield dict(block=b+1, order=order, specs=specs)


def cases(specs, arm):
    require(arm in ARMS, "unknown arm")
    jobs = batch._cases(specs, "ordered" if arm == "mutex" else arm)
    return [dict(c, engine="mutex") for c in jobs] if arm == "mutex" else jobs


def launch(root, jobs, arm, probes):
    env = os.environ.copy()
    if arm == "mutex":
        env.pop("EFFECT_STM_TRIAL", None)
    else:
        env["EFFECT_STM_TRIAL"] = arm
    cmd = [root / "bin/ordered/stm-bench", "stamp", "probe"]
    payload = runner.packed(dict(probes=probes, cases=jobs))
    start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    child = subprocess.run(cmd, input=payload, capture_output=True, pass_fds=runner.PASS_FDS,
                           env=env, timeout=300)
    end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    return dict(start=start, end=end, code=child.returncode, error=child.stderr.decode(),
                data=decode(child.stdout) if child.stdout else [])


def check_latency(row):
    c = row["counts"]
    timed = row["case"]["mode"] == "all"
    for kind, count in (("all", c["calls"]), ("committed", c["calls"]-c["limits"]), ("reply", 0)):
        record = row["latency"][kind]
        require(integer(record["n"]) and record["n"] == (count if timed else 0), "wrong sample count")
        quantiles = [record[k] for k in ("p50", "p95", "p99", "max")]
        if not record["n"]:
            require(all(v is None for v in quantiles) and record["mean"] is None, "unexpected latency")
            continue
        require(all(integer(v) for v in quantiles) and sorted(quantiles) == quantiles
                and type(record["mean"]) in (float, int) and 0 <= record["mean"] <= record["max"],
                "invalid latency")
        # Histogram::quantile reports a bucket's upper edge capped at the measured max.
        for value in quantiles[:-1]:
            mask = (1 << max(0, value.bit_length()-6)) - 1
            require(value == record["max"] or value & mask == mask, "wrong histogram bound")
    if timed:
        require(row["latency"]["all"]["p99"] > 0, "invalid whole-call p99")


def check_row(row, arm, build, seen):
    case, details, totals = row["case"], row["details"], row["counts"]
    if arm == "mutex":
        forbidden = {"trial", "effective_trial", "backend", "version_groups", "grouped_words",
                     "reuse", "reuse_min", "index", "reread", "reset_calls", *schedule.READ_FEATURES}
        require(case["engine"] == "mutex" and forbidden.isdisjoint(details)
                and not any(k.startswith("build_") for k in details), "unexpected mutex metadata")
    else:
        require(case["engine"] == "ss", "expected per-cell SS-STM")
        observe._trial(details, arm, True, build)
        paired.check_row(row, {k: v for k, v in build.items() if k != "reuse"})
        observe._stamp_counts(row)
    require(re.fullmatch("[0-9a-f]{64}", details["input_sha256"])
            and details["units_per_round"] == observe.UNITS[case["app"]][case["variant"]], "bad input")
    run.input_check(seen, dict(case, suite="stamp"), details)
    start, end = environment.stamp_interval(row)
    workers = row["workers"]
    require(len(workers) == case["workers"] and row["sources"] == ["hpet", "hpet"]
            and end - start >= PROBE_NS, "wrong workers, clock or duration")
    for i, (w, t) in enumerate(zip(workers, row["traces"], strict=True)):
        c, elapsed = w["counts"], w["elapsed_ns"]
        require(all(integer(c[k]) for k in COUNTERS) and c["success"] <= c["units"]
                and (case["app"] not in ("kmeans", "intruder") or c["success"] == c["units"])
                and w["diagnostic"] is None and integer(w["drained_calls"])
                and c["calls"] + w["drained_calls"] <= 2**32
                and not (c["eligible"] or c["leaders"] or c["members"])
                and c["limits"] <= c["retried"] <= c["calls"], "invalid worker counts")
        if arm == "mutex":
            require(c["attempts"] == c["conflicts"] == c["retried"] == 0, "mutex attempted STM")
        # A limited call contributes eight conflicts. Other retried calls contribute one to seven.
        require(c["retried"] + 7*c["limits"] <= c["conflicts"] <= 7*c["retried"] + c["limits"]
                and (case["workers"] > 1 or c["conflicts"] == 0), "invalid retries")
        require(integer(elapsed) and 0 < elapsed <= PROBE_NS and integer(w["finish_ns"]) and w["finish_ns"] >= elapsed
                and t["batch"] == [start, start + w["finish_ns"]]
                and c["round_ns"] + c["reset_ns"] <= elapsed
                and c["rounds"] <= c["round_ns"] and bool(c["rounds"]) == bool(c["round_ns"])
                and (not i or c["round_ns"] == c["reset_ns"] == 0), "invalid worker timing")
    require(all(integer(totals[k]) and totals[k] == sum(w["counts"][k] for w in workers) for k in COUNTERS)
            and totals["units"] > 0 and totals["calls"] > 0, "invalid totals")
    for metric, key in (("rate", "units"), ("success_rate", "success")):
        expected = sum(w["counts"][key] * (1e9 / w["elapsed_ns"]) for w in workers)
        require(abs(row[metric] - expected) < 1e-5, "invalid worker rate")
    # Worker zero can save the last synchronized round before a peer misses the deadline.
    # Conversely all units may finish just before the round's final check.
    size = details["units_per_round"]
    remainder = totals["units"] - totals["rounds"] * size
    require((-size if len(workers) > 1 else 0) <= remainder <= size, "inconsistent completed rounds")
    check_latency(row)
    return start, end


def check_batch(raw, jobs, arm, build, seen, root=None, probes=None):
    rows = raw["data"]
    require(isinstance(rows, list) and len(rows) <= len(jobs)
            and encode([r["case"] for r in rows]) == encode(jobs[:len(rows)]), "wrong case or order")
    previous = raw["start"]
    for row in rows:
        start, end = check_row(row, arm, build, seen)
        require(previous <= start < end <= raw["end"], "overlapping or foreign STAMP interval")
        previous = end
    # Only the per-row check emits this Case context after appending the rejected row.
    try:
        observe._exit(raw, short=False)
    except observe.ClockError:
        require(rows, "clock failure without rejected row")
        c = rows[-1]["case"]
        fields = ("app", "variant", "workers", "engine", "mode", "series", "seed")
        label = ", ".join(f"{key}: {encode(c[key])}" for key in fields)
        prefix = f"Error: Case {{ {label}, pair: None }}\n\nCaused by:\n    "
        reason = raw["error"].removeprefix(prefix)
        require(raw["error"].startswith(prefix) and paired.CLOCK_FAILURE.fullmatch(reason),
                "foreign or mixed STAMP failure")
        accepted = rows[:-1]
        retry = True
    else:
        require(len(rows) == len(jobs), "incomplete batch")
        accepted = rows
        retry = False
    if root and accepted:
        group = dict(probes=probes, cases=jobs[:len(accepted)], rows=accepted)
        runner.invoke("verify", [group], binary=root/"bin/ordered/stm-bench")
    if root and retry:
        group = dict(probes=probes, cases=[c], rows=rows[-1:])
        try:
            runner.invoke("verify", [group], binary=root/"bin/ordered/stm-bench")
        except runner.MeasurementError as error:
            require(str(error).rstrip() == "verify exited 1 Error: " + reason.rstrip(),
                    "different rejected row failure")
        else:
            raise ValueError("clock rejection did not reproduce")
    return retry


def metrics(row):
    c = row["counts"]
    if row["case"]["mode"] == "all":
        return dict(p99=row["latency"]["all"]["p99"])
    # Only worker zero times complete rounds and the intervening resets.
    rate = c["rounds"] * row["details"]["units_per_round"] * 1e9 / c["round_ns"] if c["rounds"] else None
    return dict(rate=row["rate"], success_rate=row["success_rate"], round_rate=rate,
                reset_fraction=c["reset_ns"] / row["workers"][0]["elapsed_ns"],
                success_fraction=c["success"] / c["units"],
                limit_fraction=None if row["case"]["engine"] == "mutex" else c["limits"] / c["calls"])


def paired_stats(metric, pairs):
    def absolute(i):
        values = [p[i] for p in pairs if p[i] is not None]
        return median(values) if values else None

    delta = metric.endswith("_fraction")
    values = sorted(y-x if delta else y/x for x, y in pairs
                    if x is not None and y is not None and (delta or x > 0))
    lower = metric in ("p99", "reset_fraction", "limit_fraction")
    baseline = 0 if delta else 1
    wins = sum(v < baseline if lower else v > baseline for v in values)
    return dict(n=len(values), mutex=absolute(0), stm=absolute(1), median=median(values) if values else None,
                low=values[2] if len(values) == 12 else None, high=values[9] if len(values) == 12 else None,
                wins=wins if values else None)


def summarize(layout, blocks, table):
    pairs = defaultdict(list)
    for block in table:
        for arm in ARMS[1:]:
            for left, right in zip(block["mutex"], block[arm], strict=True):
                case = left["case"]
                axes = case["app"], case["variant"], case["workers"], arm
                rhs = metrics(right)
                for key, value in metrics(left).items():
                    pairs[(*axes, key)].append((value, rhs[key]))
    output = io.StringIO()
    writer = csv.DictWriter(output, fieldnames=FIELDS, lineterminator="\n")
    writer.writeheader()
    for (app, variant, workers, arm, metric), values in sorted(pairs.items()):
        require(len(values) == blocks, "missing pairs")
        writer.writerow(dict(layout=layout, app=app, variant=variant, workers=workers, arm=arm,
                             metric=metric, blocks=blocks, **paired_stats(metric, values)))
    return output.getvalue().encode()


def walk(header, exchange, root=None):
    blocks, build = header["blocks"], header["build"]
    observe._ordered(build)
    require(header["layout"] in design.LAYOUTS and header["format"] == "stamp-mutex-v1"
            and header["schedule"] == digest(list(plans(blocks)))
            and all(re.fullmatch("[0-9a-f]{64}", s) for s in
                    (build["binary_sha256"], build["source_sha256"], header["release"])), "wrong experiment")
    table, intervals, seen = [], [], {}
    for index, plan in enumerate(plans(blocks)):
        for retry in range(10):
            block = {}
            for arm in plan["order"]:
                jobs = cases(plan["specs"], arm)
                raw = exchange(index, retry, arm, jobs)
                start, end = raw["start"], raw["end"]
                require(integer(start) and integer(end) and start < end
                        and (not intervals or intervals[-1][1] <= start), "wrong process order")
                intervals.append((start, end))
                if check_batch(raw, jobs, arm, build, seen, root, header.get("probes")):
                    break
                block[arm] = raw["data"]
            else:
                table.append(block)
                break
        else:
            raise RuntimeError("persistent clock failures")
        if root:
            print(header["layout"], f"{index+1}/{2*blocks}", retry, "clock retries", flush=True)
    return summarize(header["layout"], blocks, table), intervals


def reduced(raw):
    rows = [dict(row, traces=[dict(cpu=t["cpu"], batch=t["batch"]) for t in row["traces"]])
            for row in raw["data"]]
    return dict(raw, data=rows)


def verified_summary(path):
    """Recompute paired statistics from saved counters without executing Rust."""
    data = unseal(decode(gzip.decompress(Path(path).read_bytes())))
    header, records = data["header"], iter(data["records"])

    def exchange(index, retry, arm, jobs):
        record = next(records, None)
        require(record and record["id"] == [index, retry, arm]
                and re.fullmatch("[0-9a-f]{64}", record["sha256"]), "missing or foreign process")
        return record["raw"]

    summary, intervals = walk(header, exchange)
    env = data["environment"]
    require(next(records, None) is None and data["summary"] == runner.sha(summary)
            and env["comparison"] == "stamp-mutex" and env["suite"] == "probe"
            and re.fullmatch("[0-9a-f]{64}", env["boot"])
            and env["clocksource"] == "hpet" and env["pairs"] == header["blocks"]
            and env["processes"] == len(intervals) and env["worker_cpus"] == environment.hx90.WORKERS,
            "invalid summary or environment")
    return summary


def checked(root, source):
    # Release metadata and the embedded source digest refer to the patched tree.
    with chdir(source):
        return release.checked(root, "isolated")


def scripts():
    return {**run.scripts(), str(Path(__file__).resolve().relative_to(Path.cwd())): file_hash(__file__)}


def process(directory, root, source, blocks=None):
    collect = blocks is not None
    info = checked(root, source) if root else None
    if collect:
        directory.mkdir(parents=True)
        header = dict(format="stamp-mutex-v1", layout=root.name, blocks=blocks, build=info["build"],
                      release=digest(info), schedule=digest(list(plans(blocks))), scripts=scripts(),
                      before=snapshot(), probes=runner.invoke("preflight", binary=root/"bin/ordered/stm-bench"))
        runner.seal(directory/"header.gz", header)
    else:
        require(run.receipt(directory) == runner.read(directory/"complete.gz"), "changed or incomplete recording")
        header = runner.read(directory/"header.gz")
        blocks = header["blocks"]
    if root:
        require(header["release"] == digest(info) and header["layout"] == root.name
                and header["build"] == info["build"], "foreign release")
    before, probes = header["before"], header["probes"]
    settings = fixed(before)
    environment.check_probes(probes, settings)
    token, records = digest(header), []
    files = {"header.gz", "after.gz", "complete.gz", "portable.json.gz", "summary.csv"}

    def exchange(index, retry, arm, jobs):
        path = directory/f"batch-{index:02d}-{retry}-{arm}.gz"
        files.add(path.name)
        label = [index, retry, arm]
        if collect:
            release.verify_binary(root, header["build"], "stamp")
            raw = launch(root, jobs, arm, probes)
            runner.seal(path, dict(token=token, id=label, raw=raw))
            release.verify_binary(root, header["build"], "stamp")
        else:
            record = runner.read(path)
            require(record["token"] == token and record["id"] == label, "foreign recording")
            raw = record["raw"]
        records.append(dict(id=label, sha256=file_hash(path), raw=reduced(raw)))
        return raw

    summary, intervals = walk(header, exchange, root)
    if collect:
        runner.seal(directory/"after.gz", snapshot())
        require(header["scripts"] == scripts(), "controller changed")
    after = runner.read(directory/"after.gz")
    evidence = environment.summary("stamp-mutex", "probe", blocks, settings, [(before, after)], intervals)
    evidence["boot"] = digest(evidence["boot"])
    if root:
        require(checked(root, source) == info, "release changed")
    portable = seal(dict(header={k: v for k, v in header.items() if k not in ("before", "probes")},
                         header_sha256=token, after_sha256=digest(after), environment=evidence,
                         records=records, summary=runner.sha(summary)))
    dest = directory/"portable.json.gz"
    if collect:
        runner.publish(dest, gzip.compress(encode(portable).encode(), compresslevel=9, mtime=0))
        runner.publish(directory/"summary.csv", summary)
    else:
        require(decode(gzip.decompress(dest.read_bytes())) == portable, "portable evidence differs")
    require(verified_summary(dest) == summary == (directory/"summary.csv").read_bytes(), "wrong table")
    if collect:
        runner.seal(directory/"complete.gz", run.receipt(directory))
    require(files == {p.name for p in directory.iterdir()}, "missing or extra recording")
    return summary


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    subs = cli.add_subparsers(dest="command", required=True)
    collect = subs.add_parser("collect")
    verify = subs.add_parser("verify")
    for parser in (collect, verify):
        parser.add_argument("path", type=Path)
        parser.add_argument("--release", type=Path, required=parser is collect, help="isolated layout directory")
        parser.add_argument("--source", type=Path, default=Path("target/ss-first-study/isolated"))
    collect.add_argument("--blocks", type=int, choices=(4, 12), default=12)
    verify.add_argument("--csv", type=Path, help="check a separately distributed CSV")
    args = cli.parse_args()
    root = args.release.resolve() if args.release else None
    if root:
        require("EFFECT_STM_TRIAL" not in os.environ and "FIRST_PERF_DIR" not in os.environ, "unset trial flags")
    if args.command == "collect":
        require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            process(args.path, root, args.source, args.blocks)
    else:
        if args.path.is_file():
            require(not root, "Rust replay requires a raw directory")
            summary = verified_summary(args.path)
        else:
            summary = process(args.path, root, args.source)
        if args.csv:
            require(summary == args.csv.read_bytes(), "summary differs")
    print(args.path, "verified")


if __name__ == "__main__":
    main()
