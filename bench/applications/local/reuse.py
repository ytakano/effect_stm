"""Measure direct routing updates over longer runs with the approved local-search binary."""
import argparse
from collections import Counter
import datetime
import fcntl
from itertools import product
import os
import re
import shutil

from ..records import decode, encode, file_hash, fixed, require, seal, unseal
from . import archive, runner
from .__main__ import DEFAULT
from .check import same, select
from .matrix import CPUS, LIMITS, PLACEMENTS, SCHEMA, instances

ROUNDS = (16, 64, 256, 1024)
SEEDS = {"pilot": (4919, 4931), "full": (5003, 5009, 5011, 5021, 5023, 5039)}
CASE = "routing"


def location(prefix, stage):
    require(stage in SEEDS and re.fullmatch("[a-zA-Z0-9][a-zA-Z0-9_.-]*", prefix), "bad campaign")
    return runner.ROOT/f"{prefix}-reuse-{stage}"/CASE


def jobs(stage):
    options = [("seq", 1), *product(("direct",), PLACEMENTS)]
    series = []
    for rep, seed in enumerate(SEEDS[stage]):
        lengths = list(enumerate(ROUNDS))
        if rep % 2:
            lengths.reverse()
        for (base, instance), (offset, rounds) in product(enumerate(instances(CASE, stage)), lengths):
            # Pair by the fixed condition number regardless of execution order.
            index = base * len(ROUNDS) + offset
            start = (index + rep // 2) % len(options)
            order = options[start:] + options[:start]
            if rep % 2:
                order.reverse()
            for method, n in order:
                spec = dict(**instance, rounds=rounds, seed=seed, initial_seed=100_000+seed,
                            method=method, workers=n, cpus=CPUS[:n], verify=False, diagnostic=False)
                series.append(dict(index=index, rep=rep, spec=spec))
    return series


def prefixes(series, refs):
    """All four independent oracles must start together and agree on every shared round."""
    previous = {}
    serial = (job for job in series if job["spec"]["method"] == "seq")
    for job in sorted(serial, key=lambda j: j["spec"]["rounds"]):
        s = job["spec"]
        ref = refs[archive.refkey(job)]
        key = s["shape"], s["width"], s["seed"]
        require(len(ref["costs"]) == s["rounds"]+1, "incomplete reference")
        if key in previous:
            shorter = previous[key]
            same(shorter["input_hash"], ref["input_hash"], "different initial state")
            same(shorter["costs"], ref["costs"][:len(shorter["costs"])], "wrong cost prefix")
        previous[key] = ref


def estimate(rows):
    require(all(row["status"] == "ok" for row in rows), "incomplete reuse pilot")
    result = archive.projection(CASE, rows)
    require(result["max_seconds"] < LIMITS["seconds"] and
            result["peak_kib"] < LIMITS["address_space_mib"]*1024, "pilot over budget")
    return result


def provenance(root, stage):
    suffix = "-reuse-"+stage
    prefix = root.parent.name.removesuffix(suffix)
    require(stage in SEEDS and root.name == CASE and root.parent.name == prefix+suffix
            and re.fullmatch("[a-zA-Z0-9][a-zA-Z0-9_.-]*", prefix), "wrong reuse path")
    base = root.parent.parent
    main = base/f"{prefix}-full"/CASE
    original, _ = archive.read(main)
    require(original["stage"] == "full" and original["case"] == CASE, "wrong main experiment")
    meta = select(original["metadata"], ("binding", "environment", "timer", "latency", "memory"))
    receipt = base/f"{prefix}-validation"/"approved"/"audit.json"
    if receipt.exists():
        same(meta["binding"]["audit"], decode(receipt.read_text()), "wrong approved build")
    meta.update(run=root.parent.name, main_final=file_hash(main/"checks/final.json"),
                reuse_sha256=file_hash(__file__), prior=None)
    if stage == "full":
        pilot = base/f"{prefix}-reuse-pilot"/CASE
        _, rows = read(pilot)
        meta["prior"] = dict(stage="pilot", final=file_hash(pilot/"checks/final.json"),
                             estimate=estimate(rows))
    return meta


def make_plan(stage, meta):
    series = jobs(stage)
    return dict(schema=SCHEMA, case=CASE, stage=stage, metadata=meta, limits=LIMITS,
                jobs=series, count=len(series))


def manifest(root, stage, meta):
    plan = decode((root/"manifest.json").read_text())
    expected = dict(meta, **select(plan["metadata"], ("reference", "created")))
    same(unseal(plan), make_plan(stage, expected), "changed reuse plan, source or predecessor")
    refs = archive.check_reference(root, plan)
    prefixes(plan["jobs"], refs)
    return plan, refs


def observations(root, plan, refs, partial=False):
    checks = root/"checks"
    if not partial:
        same(unseal(decode((checks/"final.json").read_text())), archive.finish(plan, root),
             "changed reuse archive")
    require(not (checks/"pending.json").exists() and not list(checks.glob("counterexample-*")),
            "open segment or counterexample")
    end, offset = archive.segments(root, plan)
    require(partial or end == plan["count"], "incomplete measurement")
    log = root/"runs.jsonl"
    require(log.stat().st_size == offset, "unqualified or extra rows")
    paired, rows, previous_end = {}, [], 0
    with log.open("rb") as fp:
        for i, line in enumerate(fp):
            record = decode(line)
            require(encode(record).encode()+b"\n" == line, "noncanonical row")
            row = unseal(record)
            runner.checked(plan, i, row, paired, refs)
            if row["status"] != "timeout":
                metrics = row["metrics"]
                require(previous_end < metrics["start_raw_ns"], "overlapping or reordered jobs")
                previous_end = metrics["end_raw_ns"]
            rows.append(row)
    return rows


def read(root):
    stage = root.parent.name.rsplit("-", 1)[-1]
    plan, refs = manifest(root, stage, provenance(root, stage))
    return plan, observations(root, plan, refs)


def check_live(meta):
    same(runner.binding(), meta["binding"], "wrong build for reuse")
    same(fixed(runner.environment()), meta["environment"], "wrong environment for reuse")
    require(file_hash(__file__) == meta["reuse_sha256"], "reuse source changed")


def collect(root, stage, fd):
    require(os.sched_getaffinity(0) == {0}, "use control CPU 0")
    meta = provenance(root, stage)
    check_live(meta)
    checks = root/"checks"
    if not root.exists():
        series = jobs(stage)
        evidence = runner.references(series, fd)
        prefixes(series, unseal(evidence)["cases"])
        check_live(meta)
        checks.mkdir(parents=True)
        runner.save(checks/"reference.json", evidence)
        saved = dict(meta, reference=file_hash(checks/"reference.json"),
                     created=datetime.datetime.now(datetime.UTC).isoformat())
        (root/"runs.jsonl").touch(exist_ok=False)
        runner.save(root/"manifest.json", seal(make_plan(stage, saved)))
    plan, refs = manifest(root, stage, meta)
    if (checks/"final.json").exists():
        return plan, observations(root, plan, refs)
    runner.recover(root, plan)
    start = len(observations(root, plan, refs, partial=True))
    while start < plan["count"]:
        require(shutil.disk_usage(root).free > 2 << 30, "less than 2 GiB free")
        start = runner.segment(root, plan, start, refs, 60, fd)
        if file_hash(__file__) != meta["reuse_sha256"]:
            runner.save(checks/f"counterexample-source-{start}.json", {"error": "reuse source changed"})
            raise ValueError("reuse source changed")
    rows = observations(root, plan, refs, partial=True)
    require(len(rows) == plan["count"], "incomplete measurement")
    same(provenance(root, stage), meta, "reuse predecessor changed")
    runner.save(checks/"final.json", seal(archive.finish(plan, root)))
    return plan, observations(root, plan, refs)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("command", choices=("collect", "verify", "report"))
    cli.add_argument("--stage", choices=SEEDS, required=True)
    cli.add_argument("--prefix", default=DEFAULT)
    args = cli.parse_args()
    root = location(args.prefix, args.stage)
    if args.command == "collect":
        with (runner.ROOT/".measurement.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            _, rows = collect(root, args.stage, lock.fileno())
    else:
        plan, rows = read(root)
        if args.command == "report":
            from .report import report
            report(plan, rows, root)
    print(root, dict(Counter(r["status"] for r in rows)), flush=True)
    if args.stage == "pilot":
        print(encode(estimate(rows)))


if __name__ == "__main__":
    main()
