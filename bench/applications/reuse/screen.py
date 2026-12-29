"""Run paired reuse screens from the isolated source tree with PYTHONPATH=."""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
from itertools import pairwise
import math
import os
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory

from bench.applications.optimization import control, environment, stats
from bench.applications.records import decode, digest, file_hash, require, seal, unseal
from bench.applications.reread import build, quick
from bench.applications.runner import save
from bench.stamp import paired, runner, schedule

LIVE = Path(__file__).resolve().parents[3]
CPUS = {"ordered": "2", "always": "4", "capacity": "6", "prefix": "8"}
STAGES = ("main", "guard", "vacation")


def releases(root):
    root.mkdir(parents=True)
    source = build.shared.freeze(root)
    with ThreadPoolExecutor(max_workers=len(CPUS)) as pool:
        jobs = [pool.submit(build.release, root, variant, cpu, source) for variant, cpu in CPUS.items()]
        for job in jobs:
            job.result()
    require(build.shared.freeze(root) == source, "release source changed")


def evidence(root):
    source = unseal(decode((root/"source.json").read_bytes()))
    require(source["origin"]["sources"] == build.shared.sources()
            and source["archive"] == file_hash(root/"source.tar.gz"), "changed source or archive")
    builds = {}
    for variant in CPUS:
        directory = root/"bin"/variant
        path = directory/"build.json"
        record = unseal(decode(path.read_bytes()))
        info = paired.identity(directory/"stm-bench")
        coverage, hashes = record["coverage"], record["artifacts"]
        require(record["variant"] == variant == schedule.reuse_variant(info)
                and record["source"] == file_hash(root/"source.json") and record["identity"] == info
                and record["features"] == paired.features(info) == build.FEATURES[variant]
                and info["binary_sha256"] == coverage["binary_sha256"] == hashes["stm-bench"]
                and coverage["link_sha256"] == hashes["stm-bench.map"]
                and "ss_search" in hashes and hashes == {p.name: file_hash(p) for p in directory.iterdir()
                                                         if p != path}, f"wrong release {variant}")
        builds[variant] = dict(info=info, build=file_hash(path), short=hashes["ss_search"])
    for name, (a, b) in schedule.REUSE.items():
        paired.check_builds(name, dict(left=builds[a]["info"], right=builds[b]["info"]))
    require(len({b["short"] for b in builds.values()}) == len(builds), "duplicate short binary")
    cases = paired.checks() + paired.diagnostics()
    require(len(cases) == 100, "unexpected STAMP smoke plan")
    paths = [*build.script_paths(), *(Path(m.__file__).resolve().relative_to(Path.cwd())
             for m in (quick, paired, runner, quick.aggregate, stats, environment))]
    return dict(source=file_hash(root/"source.json"), builds=builds, checks=len(cases), plan=digest(cases),
                features=schedule.REUSE_FEATURES, driver=file_hash(__file__),
                procedures={str(p): file_hash(p) for p in paths})


def preflight(root, collect):
    path = root/"preflight.json"
    record = evidence(root)
    if collect:
        require(not path.exists(), "preflight already recorded")
        affinity = os.sched_getaffinity(0)
        try:
            cpus = set(range(0, 16, 2))
            os.sched_setaffinity(0, cpus)
            require(os.sched_getaffinity(0) == cpus, "wrong smoke CPUs")
            for variant, item in record["builds"].items():
                paired.smoke(root/"bin"/variant/"stm-bench", item["info"])
        finally:
            os.sched_setaffinity(0, affinity)
        require(record == evidence(root), "release changed during smoke")
        save(path, seal(dict(evidence=record, finished=datetime.now(UTC).isoformat())))
    saved = unseal(decode(path.read_bytes()))
    require(saved["evidence"] == record, "preflight no longer matches this release")
    return saved


def misses(row):
    result = []
    for metric in stats.metrics(row):
        direction, target = stats.GUARDS[metric]
        if (row[metric] < target if direction == ">=" else row[metric] > target):
            result.append(metric)
    return " ".join(result)


def summarize(tables, labels, samples):
    n = labels["pairs"]
    for key, trials in sorted(samples.items()):
        record = dict(labels, **dict(zip(stats.KEY, key, strict=True)))
        require(sorted(trials) == list(range(n)), "missing pairs")
        observations = []
        for i in range(n):
            sample = trials[i]
            first = "right" if i % 2 else "left"
            require(sample["first"] == first, "wrong order")
            row = dict(record, pair=i+1, first=first, p99_first="left" if i % 2 else "right")
            for side in paired.SIDES:
                for metric in ("rate", "p99_ns", "latency_calls", "calls", "attempts", "conflicts", "limits"):
                    row[side+"_"+metric] = sample[side+"_"+metric]
                row[side+"_units"] = sample[side+("_units" if key[0] == "stamp" else "_calls")]
                row[side+"_success"] = sample[side+("_success" if key[0] == "stamp" else "_committed")]
            for metric in quick.METRICS:
                row[metric] = sample[metric]
                require(math.isfinite(row[metric]) and (row[metric] > 0 if metric in ("speed", "p99")
                        else abs(row[metric]) <= 1), "invalid paired metric")
            row["input_sha256"] = sample.get("left_input_sha256", "")
            observations.append(row)
        tables["pairs"].extend(observations)
        summary = record.copy()
        for metric in (*quick.METRICS, "left_rate", "right_rate", "left_p99_ns", "right_p99_ns"):
            values = [r[metric] for r in observations]
            summary[metric] = median(values)
            if metric in quick.METRICS:
                bounds = stats.interval(values, n) if n == 12 else {}
                for bound in ("low", "high"):
                    summary[metric+"_"+bound] = bounds.get(bound)
        summary.update(speed_pct=100*(summary["speed"]-1), p99_pct=100*(summary["p99"]-1),
                       success_pp=100*summary["success"], limit_pp=100*summary["limit"],
                       misses=misses(summary))
        tables["medians"].append(summary)


def decisions(rows):
    groups = {}
    for row in rows:
        key = row["stage"], stats.identity(row)
        trials = groups.setdefault(key, {})
        label = row["comparison"], row["pairs"]
        require(label not in trials, "duplicate comparison for one condition")
        trials[label] = row
    for (stage, key), trials in groups.items():
        aa = "ordered-aa"
        for name in sorted({c for c, _ in trials}):
            initial = trials.get((name, 6))
            baseline = trials.get((aa, 6))
            follow = trials.get((name, 12))
            noise = trials.get((aa, 12))
            sample = follow or initial
            if not initial or not baseline:
                status = "incomplete"
            elif noise and noise["misses"]:
                status = "hold"
            elif (baseline["misses"] or initial["misses"]) and (not follow or (baseline["misses"] and not noise)):
                status = "recheck"
            else:
                status = "miss" if sample["misses"] else "maintained"
            yield dict(stage=stage, comparison=name, **dict(zip(stats.KEY, key, strict=True)),
                       initial=initial and initial["misses"], aa_initial=baseline and baseline["misses"],
                       aa_repeat=noise and noise["misses"], pairs=sample["pairs"], status=status,
                       misses=sample["misses"], **{k: sample[k] for k in quick.METRICS})


def replay(root, directory, tables):
    opts = runner.read(directory/"options.gz")
    stage, name, n = opts["stage"], opts["comparison"], opts["pairs"]
    require(stage in STAGES and name in schedule.REUSE and n in (6, 12) and opts["long"] is False,
            "foreign screening options")
    groups, blocks = quick.plans(**opts)
    expected = {"options.gz", "before.gz", "clock.gz", "after.gz", "pairs.csv", "complete.gz", *blocks}
    expected.update(f"group-{i:03}.gz" for i in range(len(groups)))
    if stage == "main":
        expected.update(f"reserve-{s}.gz" for s in paired.SIDES)
    require({p.name for p in directory.iterdir() if p.is_file() and not p.is_symlink()} == expected
            and len(list(directory.iterdir())) == len(expected), "unexpected or missing block files")
    for first, second in groups:
        p = first["pair"]
        side = "left" if (p["number"] % 2 == 1) == (first["mode"] == "none") else "right"
        require(p["side"] == side != second["pair"]["side"], "wrong STAMP mode order")
    for block in blocks.values():
        jobs = block["jobs"]
        for first, second in zip(jobs[::2], jobs[1::2], strict=True):
            side = "left" if (first["rep"] % 2 == 0) == (first["spec"]["mode"] == "none") else "right"
            require(first["side"] == side != second["side"], "wrong short mode order")
    samples = quick.process(root, directory)
    left, right = schedule.REUSE[name]
    labels = dict(block=str(directory.relative_to(root)), stage=stage, comparison=name, left=left,
                  right=right, pairs=n)
    summarize(tables, labels, samples)
    if stage == "main":
        for side in paired.SIDES:
            [row] = runner.read(directory/f"reserve-{side}.gz")
            d = row["details"]
            scans = d["reserve"]
            tables["reserve"].append(dict(labels, side=side, variant=labels[side], units=row["counts"]["units"],
                success=row["counts"]["success"], reroutes=d["reroutes"],
                successful_words=sum(i*v for i, v in enumerate(scans["m"])),
                **{k: v for k, v in scans.items() if k != "m"}))
    before, after = (runner.read(directory/f"{k}.gz") for k in ("before", "after"))
    tables["blocks"].append(dict(labels, start=before["utc"], end=after["utc"],
        seconds=(datetime.fromisoformat(after["utc"])-datetime.fromisoformat(before["utc"])).total_seconds(),
        environment=digest(paired.fixed(before)), receipt=file_hash(directory/"complete.gz")))


def report(root, directories, saved, out):
    tables = defaultdict(list)
    for path in directories:
        replay(root, path, tables)
    times = sorted((datetime.fromisoformat(r["start"]), datetime.fromisoformat(r["end"]))
                   for r in tables["blocks"])
    require(all(datetime.fromisoformat(saved["finished"]) <= a < b for a, b in times)
            and all(a[1] <= b[0] for a, b in pairwise(times))
            and len({r["environment"] for r in tables["blocks"]}) <= 1, "inconsistent measurement windows")
    tables["decisions"] = list(decisions(tables["medians"]))
    for row in tables["decisions"]:
        if row["status"] != "maintained":
            key = ":".join("-" if k is None else str(k) for k in stats.identity(row))
            print(row["status"], row["comparison"], row["stage"], "--only", key, row["misses"])
    if out is None:
        return
    evidence = saved["evidence"]
    for variant, item in evidence["builds"].items():
        info = item["info"]
        tables["binaries"].append(dict(variant=variant, features=" ".join(paired.features(info)),
            reuse=info["reuse"], reread=info["reread"], reuse_min=info["reuse_min"],
            source=info["source_sha256"], generator=info["generator_sha256"], stamp=info["binary_sha256"],
            short=item["short"], build=item["build"], checks=evidence["checks"],
            preflight=file_hash(root/"preflight.json")))
    require(not out.exists() and not out.is_relative_to(root), "choose a new output outside the run")
    out.parent.mkdir(exist_ok=True, parents=True)
    with TemporaryDirectory(dir=out.parent) as tmp:
        directory = Path(tmp)/"tables"
        for name, rows in tables.items():
            control.write(directory/(name+".csv"), rows)
        directory.rename(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("build")
    commands.add_parser("preflight")
    run = commands.add_parser("quick")
    run.add_argument("comparison", choices=schedule.REUSE)
    run.add_argument("stage", choices=STAGES)
    run.add_argument("directory", type=Path)
    run.add_argument("--only", action="append", metavar="SUITE:APP:INPUT:METHOD:WORKERS")
    run.add_argument("--pairs", type=int, default=6, choices=(6, 12))
    commands.add_parser("verify").add_argument("directories", nargs="*", type=Path)
    export = commands.add_parser("export")
    export.add_argument("directories", nargs="+", type=Path)
    export.add_argument("--out", type=Path, required=True)
    args = parser.parse_args(argv)
    root = args.root.resolve()
    require(Path(runner.__file__).resolve() == Path.cwd()/"bench/stamp/runner.py"
            and set(schedule.REUSE_FEATURES) == CPUS.keys(), "use patched source on PYTHONPATH")
    runner.MEASUREMENT_LOCK = LIVE/"results/applications/.measurement.lock"

    def block(path):
        directory = root/path
        require(directory.resolve() == directory and root in directory.parents, "foreign measurement path")
        return directory

    if args.command == "quick":
        require(args.comparison in schedule.REUSE, "unknown comparison")
        with runner.measurement_lock():
            preflight(root, False)
        quick.run(root, block(args.directory), comparison=args.comparison, stage=args.stage, pairs=args.pairs,
                  long=False, only=args.only)
        return
    with runner.measurement_lock():
        if args.command == "build":
            releases(root)
        else:
            saved = preflight(root, args.command == "preflight")
            if args.command != "preflight":
                report(root, [block(d) for d in args.directories], saved,
                       args.out.resolve() if args.command == "export" else None)


if __name__ == "__main__":
    main()
