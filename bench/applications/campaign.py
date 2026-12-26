"""Run complete, resumable comparison groups and verify offline regeneration."""
import argparse
from collections import Counter, defaultdict
from pathlib import Path
from statistics import median
import tempfile

from .matrix import TARGETS, schedule
from .records import decode, file_hash, manifest, read, require, seal
from .report import summarize
from .runner import ROOT, binding, plan_run, run, save, verify

STAGES = {
    "smoke": TARGETS,
    "batch": ("graph",),
    "pilot": TARGETS,
    "verify": ("graph", "honeycomb"),
    "full": TARGETS,
    "diagnostic": ("honeycomb", "graph"),
    "memory": ("external",),
}


def directory(prefix, stage):
    require(Path(prefix).name == prefix and prefix not in ("", ".", ".."), "invalid campaign")
    return ROOT / f"{prefix}-{stage}"


def compatible(reference, current, stage):
    require(reference["stage"] == stage and reference["target"] == current["target"],
            f"wrong {stage} evidence")
    for field in ("binding", "environment", "eligibility", "replay"):
        require(reference["metadata"].get(field) == current["metadata"].get(field),
                f"{stage} {field} changed")
    require(reference["eligible"] == current["eligible"], f"{stage} admission changed")
    if stage != "batch":
        require(reference["batch"] == current["batch"], f"{stage} batch changed")


def choose(rows):
    """B=1 is a serial control. Pair B=64 with B=1024 on identical work."""
    matched = defaultdict(dict)
    for row in rows:
        spec = row["job"]["spec"]
        if spec["method"] != "ss-auto" or spec["batch"] == 1:
            continue
        require(row["status"] == "ok", "incomplete SS-auto batch trial")
        key = tuple(spec[k] for k in ("case", "shape", "prob", "clock", "size", "workers",
                                     "seed", "initial_seed"))
        require(spec["batch"] not in matched[key], "duplicate batch point")
        matched[key][spec["batch"]] = row["metrics"]["wall_ns"]
    require(len(matched) == 24 and all(set(v) == {64, 1024} for v in matched.values()),
            "missing batch pair")
    ratios = [v[64]/v[1024] for v in matched.values()]
    return dict(pairs=len(ratios), median_64_over_1024=median(ratios),
                batch=1024 if median(ratios) >= 1 else 64)


def costs(plan, rows, size):
    """Estimate each full row from two pilot launches, retaining cutoffs."""
    def key(job):
        spec = job["spec"]
        shape = "jitter" if spec["shape"] == "irregular" else spec["shape"]
        return (job["copies"], shape, *(spec.get(k) for k in
                ("case", "size", "prob", "clock", "distribution", "workers", "method")))

    observed = defaultdict(list)
    rss = []
    for r in rows:
        stats = r.get("metrics")
        elapsed = stats["wall_ns"]/1e9 if stats else r["elapsed_s"]
        observed[key(r["job"])].append(elapsed)
        if stats:
            rss.append(stats["rss_kib"] * r["job"]["copies"])
    jobs = schedule(plan["target"], "full", plan["batch"], plan["eligible"])
    require(all(len(observed[key(j)]) == 2 for j in jobs), "missing pilot")
    return dict(planned=len(jobs), pilot=len(rows), status=dict(Counter(r["status"] for r in rows)),
                seconds=sum(median(observed[key(j)]) for j in jobs),
                slow_pair_seconds=sum(max(observed[key(j)]) for j in jobs),
                largest_child_kib_times_copies=max(rss, default=None),
                jsonl_bytes=round(size*len(jobs)/len(rows)), pilot_checksum=plan["checksum"])


def budget(prefix):
    estimates = {}
    for target in TARGETS:
        path = directory(prefix, "pilot") / target
        plan, rows = read(path)
        require(plan["stage"] == "pilot" and plan["target"] == target, "wrong pilot")
        estimates[target] = costs(plan, rows, (path/"runs.jsonl").stat().st_size)
    memory, runs = read(directory(prefix, "memory")/"external")
    compatible(memory, manifest(directory(prefix, "pilot")/"external"), "memory")
    estimates["group_rss_kib"] = max((r["group_rss"]["max_sum_kib"] or 0 for r in runs
                                      if "group_rss" in r), default=None)
    require(estimates["group_rss_kib"] and all(r["status"] == "ok" for r in runs),
            "incomplete group memory pilot")
    return estimates


def checked_file(path, content):
    if path.exists():
        require(decode(path.read_text()) == seal(content), f"stale decision at {path}")
    else:
        save(path, seal(content))


def selection(prefix):
    folder = directory(prefix, "batch")
    plan, rows = read(folder/"graph")
    require(plan["stage"] == "batch" and plan["target"] == "graph", "wrong batch evidence")
    decision = dict(manifest=plan["checksum"], runs=file_hash(folder/"graph/runs.jsonl"), **choose(rows))
    checked_file(folder/"choice.json", decision)
    return decision["batch"]


def replay(root, update=False):
    verify(root)
    if update:
        summarize(root, root)
    with tempfile.TemporaryDirectory() as tmp:
        other = Path(tmp)
        summarize(root, other)
        for file in other.iterdir():
            require((root/file.name).read_bytes() == file.read_bytes(),
                    f"regenerated {file.name} differs")


def prepare(prefix, stage, eligibility):
    batch = selection(prefix) if stage in ("pilot", "verify", "full", "diagnostic") else 1024
    if stage == "full":
        estimates = budget(prefix)
        checked_file(directory(prefix, "pilot")/"budget.json", estimates)
        for target in TARGETS:
            pilot, rows = read(directory(prefix, "pilot")/target)
            require(pilot["metadata"]["binding"] == binding(target), "implementation changed after pilot")
            require(all(r["status"] in {"ok", "initial", "unreached", "retry_limit"} for r in rows),
                    "pilot failure requires a new plan")
            if target in STAGES["verify"]:
                verified, checks = read(directory(prefix, "verify")/target)
                compatible(verified, pilot, "verify")
                require(all(r["status"] in {"ok", "initial", "unreached", "retry_limit"} for r in checks),
                        "reference checks needed")
    for target in STAGES[stage]:
        path = directory(prefix, stage)/target
        chosen = batch if target == "graph" else 1024
        if not (path/"manifest.json").is_file():
            plan_run(path, target, stage, chosen, eligibility if target == "external" else None)
        current = manifest(path)
        require(current["target"] == target and current["stage"] == stage
                and current["batch"] == chosen and current["metadata"]["run"] == path.parent.name,
                "wrong campaign")
        require(current["metadata"]["binding"] == binding(target), "campaign implementation changed")
        if target == "graph" and stage in ("pilot", "verify", "full", "diagnostic"):
            compatible(manifest(directory(prefix, "batch")/target), current, "batch")
        if target == "external":
            require(current["metadata"]["eligibility"] == file_hash(eligibility), "different eligibility")
            if stage in ("pilot", "full"):
                compatible(manifest(directory(prefix, "memory")/target), current, "memory")
        if stage in ("full", "diagnostic"):
            compatible(manifest(directory(prefix, "pilot")/target), current, "pilot")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("prefix")
    parser.add_argument("stage", choices=STAGES)
    parser.add_argument("action", choices=("plan", "run", "replay"))
    parser.add_argument("--segment-seconds", type=int,
                        help="pause after a complete comparison group, with exit code 75")
    parser.add_argument("--eligibility", type=Path,
                        default=ROOT/"g3-20261226/graph/eligibility.json")
    args = parser.parse_args()
    if args.segment_seconds is not None and (args.action != "run" or args.segment_seconds <= 0):
        parser.error("a positive segment duration is available only for run")
    folder = directory(args.prefix, args.stage)
    if args.action != "replay":
        prepare(args.prefix, args.stage, args.eligibility)
        if args.action == "plan":
            return
    for target in STAGES[args.stage]:
        path = folder/target
        if args.action == "run" and not (path/"checks/final.json").exists():
            if not run(path, args.segment_seconds):
                raise SystemExit(75)
        replay(path, args.action == "run")
    if args.stage == "batch":
        print("selected B", selection(args.prefix), flush=True)
    if args.stage == "pilot":
        data = budget(args.prefix)
        print(data, flush=True)
        checked_file(folder/"budget.json", data)


if __name__ == "__main__":
    main()
