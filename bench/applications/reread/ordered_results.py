"""Replay the adopted SS-STM ordered-write screen and its independent rechecks."""
import argparse
from collections import defaultdict
from datetime import UTC, datetime
from math import isfinite
import os
from pathlib import Path
from statistics import median

from bench.stamp import paired, runner
from ..optimization import control, stats
from ..records import decode, file_hash, fixed, require, seal, unseal
from ..runner import save
from . import quick, trial
from .screen_results import rows

STAGES = ("scaling", "guard")
SIDES = ("left", "right")
PRIMARY = ("stamp", "labyrinth", 1, "ss", 7)
HERE = Path(__file__).resolve().parent
CPUS = list(range(0, 16, 2))


def evidence(root):
    cases = paired.checks() + paired.diagnostics()
    require(len(cases) == 100, "changed STAMP smoke plan")
    return dict(run=root.name, binding=trial.binding(root, "ordered"), cpus=CPUS,
                checks_per_side=len(cases), protocol=file_hash(HERE/"ordered/protocol.md"),
                probe=file_hash(HERE/"ordered_probe.rs"), orders=file_hash(root/"probes/orders.csv"))


def preflight(root):
    def fresh():
        require(not any((root/name).exists() for name in ("micro", "quick", "preflight.json")),
                "preflight requires a fresh unmeasured release")
        require(os.sched_getaffinity(0) == set(CPUS), "pin preflight to CPUs 0,2,...,14")

    with runner.measurement_lock():
        fresh()
        before = evidence(root)
        for side, variant in zip(SIDES, ("baseline", "ordered"), strict=True):
            paired.smoke(root/"bin"/variant/"stm-bench", before["binding"]["builds"][side])
        fresh()
        require(before == evidence(root), "preflight inputs changed")
        save(root/"preflight.json", seal(dict(before, finished=datetime.now(UTC).isoformat())))


def selector(key):
    return ":".join("-" if value is None else str(value) for value in key)


def outside(row):
    threshold = 1.05 if row["comparison"] == "ordered" and stats.identity(row) == PRIMARY else .97
    return (row["speed"] < threshold or row["p99"] > 1.05 or
            (row["suite"] == "stamp" and (row["success"] < -.01 or row["limit"] > .01)))


def selections(medians):
    selected = {stage: set() for stage in STAGES}
    for row in medians:
        key = stats.identity(row)
        if row["outside"] and (row["stage"] == "guard" or key == PRIMARY):
            selected[row["stage"]].add(selector(key))
    return {stage: sorted(keys) for stage, keys in selected.items() if keys}


def observations(plain, timed, detailed):
    counts, latency = plain["counts"], timed["latency"]["all"]
    require(plain["latency"]["all"]["n"] == 0 and latency["n"] == timed["counts"]["calls"] > 0,
            "missing or mixed call timing")
    require(counts["units"] > 0, "missing STAMP units")
    result = dict(rate=plain["rate"], success_rate=plain["success_rate"])
    if detailed:
        require(counts["attempts"] > 0 and plain["details"]["units_per_round"] == 64
                and counts["rounds"] >= 0 and (not counts["rounds"] or counts["round_ns"] > 0),
                "invalid completed rounds")
        result.update(calls_per_unit=counts["calls"]/counts["units"],
                      conflicts_per_attempt=counts["conflicts"]/counts["attempts"],
                      **{"call_"+k+"_ns": latency[k] for k in ("mean", "p50", "p95")})
    result["call_p99_ns"] = latency["p99"]
    require(all(value is not None and isfinite(value) and value >= 0 for value in result.values())
            and result["rate"] > 0, "invalid STAMP measurement")
    if detailed:
        result["complete_rate"] = 64e9*counts["rounds"]/counts["round_ns"] if counts["rounds"] else None
    return result


def stamp_pair(record, modes):
    key = stats.identity(record)
    plain, timed = (modes.pop((key, record["pair"], mode)) for mode in ("none", "all"))
    require(record["first"] == next(iter(plain)) != next(iter(timed)), "different mode order")
    detailed = record["stage"] == "scaling"
    values = {s: observations(plain[s], timed[s], detailed) for s in SIDES}
    result = dict(record, call_first=next(iter(timed)))
    stamp = dict(record)
    for side, obs in values.items():
        result.update({side+"_"+k: v for k, v in obs.items()})
        stamp.update({side+"_"+k: obs[k] for k in ("rate", "success_rate", "call_p99_ns")})
        counts = plain[side]["counts"]
        stamp[side+"_success_fraction"] = counts["success"]/counts["units"]
    stamp["success_fraction_ratio"] = stats.ratio(stamp["right_success_fraction"], stamp["left_success_fraction"])
    for name, field in (("speed", "rate"), ("p99", "call_p99_ns"), ("success_speed", "success_rate")):
        ratio = stats.ratio(values["right"][field], values["left"][field])
        require(name not in record or record[name] == ratio, "STAMP ratio differs from paired rows")
        stamp[name] = result[name] = ratio
    if detailed:
        result["complete_speed"] = stats.ratio(result["right_complete_rate"], result["left_complete_rate"])
    return stamp, result if detailed else None


def scale_pairs(samples):
    # Rechecks contain only the main condition. Never borrow a six-pair baseline.
    bases = {(s["phase"], s["comparison"], s["pair"]): s for s in samples if s["workers"] == 1}
    for sample in samples:
        base = bases.get((sample["phase"], sample["comparison"], sample["pair"]))
        require(base or sample["phase"] == "check", "missing one-worker pair")
        for kind in ("", "complete_"):
            for side in SIDES:
                prefix = side+"_"+kind
                speedup = stats.ratio(sample[prefix+"rate"], base[prefix+"rate"] if base else None)
                sample[prefix+"speedup"] = speedup
                sample[prefix+"efficiency"] = stats.ratio(speedup, sample["workers"])
            a, b = (sample[s+"_"+kind+"efficiency"] for s in SIDES)
            sample[kind+"efficiency_delta_pp"] = None if None in (a, b) else 100*(b-a)


def summarize(samples, *, detailed=False):
    groups = defaultdict(list)
    for sample in samples:
        groups[(sample["phase"], sample["comparison"], *stats.identity(sample))].append(sample)
    for (phase, comparison, *key), group in groups.items():
        n = 6 if phase == "initial" else 12
        require(len(group) == n and all(r["pair"] == i+1 and r["first"] == SIDES[i % 2]
                for i, r in enumerate(group)), "missing or reordered pair")
        summary = dict(phase=phase, comparison=comparison, stage=group[0]["stage"],
                       **dict(zip(stats.KEY, key)), pairs=n)
        fields = group[0].keys() - summary.keys() - {"pair", "first", "call_first"}
        for field in sorted(fields) if detailed else quick.METRICS:
            values = [r[field] for r in group if r[field] is not None]
            summary[field] = median(values) if values else None
            if ("complete_" in field or "efficiency" in field or "speedup" in field
                    or field in ("success_speed", "success_fraction_ratio")):
                summary[field+"_n"] = len(values)
        summary["outside"] = outside(summary)
        yield summary


def block(root, directory, phase, stage, comparison, only, inputs, previous_raw=0):
    options = runner.read(directory/"options.gz")
    n = 6 if phase == "initial" else 12
    recorded = options.get("only")
    require({k: v for k, v in options.items() if k != "only"} ==
            dict(comparison=comparison, stage=stage, pairs=n, long=False), "wrong screening options")
    scope = quick.conditions(stage, only)
    require((recorded is None) == (only is None) and quick.conditions(stage, recorded) == scope,
            "wrong recheck subset")
    groups, shorts = quick.plans(**options)
    names = {"before.gz", "after.gz", "options.gz", "clock.gz", "complete.gz", "pairs.csv",
             *shorts, *(f"group-{i:03d}.gz" for i in range(len(groups)))}
    if stage == "scaling":
        names.update({"reserve-left.gz", "reserve-right.gz"})
    require({p.name for p in directory.iterdir()} == names, "missing or extra block files")
    quick.process(root, directory)
    if stage == "scaling":
        for side in SIDES:
            checks = runner.read(directory/f"reserve-{side}.gz")
            quick.check_input(inputs, checks[0])
            previous_raw = quick.check_times(checks, previous_raw)
    modes = {}
    for i, cases in enumerate(groups):
        raw = runner.read(directory/f"group-{i:03d}.gz")["rows"]
        require([r["case"] for r in raw] == cases, "different STAMP pair")
        previous_raw = quick.check_times(raw, previous_raw)
        for row in raw:
            quick.check_input(inputs, row)
        case = cases[0]
        key = ("stamp", case["app"], case["variant"], case["engine"], case["workers"])
        index = key, case["pair"]["number"], case["mode"]
        require(index not in modes, "duplicate mode")
        modes[index] = {r["case"]["pair"]["side"]: r for r in raw}
    # quick.process already checked every short job inside its RAW window.
    for name in shorts:
        lines = (directory/name).read_bytes().splitlines()
        start, end = decode(lines[0])["start"], decode(lines[-1])["end"]
        require(previous_raw <= start < end, "overlapping RAW short block")
        previous_raw = end
    expected = {(k, i) for k in scope for i in range(1, n+1)}
    pairs, details, stamps = [], [], []
    for row in rows(directory/"pairs.csv"):
        record = dict(phase=phase, **row)
        record.update(workers=int(row["workers"]), pair=int(row["pair"]),
                      input=int(row["input"]) if row["input"] else None,
                      **{k: float(row[k]) for k in quick.METRICS})
        key = stats.identity(record), record["pair"]
        require(key in expected and record["stage"] == stage and record["comparison"] == comparison
                and all(isfinite(record[k]) for k in quick.METRICS), "invalid screening pair")
        expected.remove(key)
        pairs.append(record)
        if record["suite"] == "stamp":
            stamp, detail = stamp_pair(record, modes)
            stamps.append(stamp)
            if detail:
                details.append(detail)
    require(not expected and not modes, "incomplete pairs or modes")
    return pairs, details, stamps, previous_raw


def export(root, out, initial=False):
    record = unseal(decode((root/"preflight.json").read_bytes()))
    finished = datetime.fromisoformat(record.pop("finished"))
    require(record == evidence(root), "changed preflight evidence")
    micro = root/"micro"
    trial.verify(root, micro)
    meta = unseal(decode((micro/"complete.json").read_bytes()))
    require(meta["pairs"] == 6 and meta["binding"] == record["binding"], "wrong controls")
    env = unseal(decode((micro/"environment.json").read_bytes()))
    settings, previous = fixed(env["after"]), datetime.fromisoformat(env["after"]["utc"])
    require(finished <= datetime.fromisoformat(env["before"]["utc"]) <= previous,
            "preflight must precede the controls")
    previous_raw = 0
    pairs, details, stamps, inputs, names = [], [], [], {}, set()
    todo = dict.fromkeys(STAGES)
    for phase in ("initial", "check"):
        for stage, only in todo.items():
            for comparison in ("aa", "ordered"):
                name = ("" if phase == "initial" else "check-")+stage+"-"+comparison
                names.add(name)
                directory = root/"quick"/name
                before, after = (runner.read(directory/(s+".gz")) for s in ("before", "after"))
                start, end = (datetime.fromisoformat(e["utc"]) for e in (before, after))
                require(fixed(before) == settings and previous <= start < end, "changed HX90 or block order")
                previous = end
                samples, extra, stamp_rows, previous_raw = block(root, directory, phase, stage, comparison,
                                                                only, inputs, previous_raw)
                pairs.extend(samples)
                details.extend(extra)
                stamps.extend(stamp_rows)
        if phase == "initial":
            todo = selections(summarize(pairs))
            if initial:
                break
    found = {p.name for p in (root/"quick").iterdir()}
    if initial:
        found -= {f"check-{s}-{c}" for s in todo for c in ("aa", "ordered")}
    require(found == names, "incorrect screening blocks")
    scale_pairs(details)
    summaries = list(summarize(pairs))
    scaling_rows = list(summarize(details, detailed=True))
    stamp_rows = list(summarize(stamps, detailed=True))
    out.mkdir(parents=True, exist_ok=False)
    for name, table in (("loops", rows(micro/"loops.csv")), ("pairs", pairs), ("medians", summaries),
                        ("scaling_pairs", details), ("scaling", scaling_rows), ("stamp", stamp_rows)):
        control.write(out/(name+".csv"), table)
    for stage, keys in todo.items():
        print("--stage", stage, "--pairs 12", *("--only "+k for k in keys))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("out", nargs="?", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--initial", action="store_true", help="verify only the initial six-pair blocks")
    mode.add_argument("--preflight", action="store_true", help="check both releases before measurement")
    args = parser.parse_args()
    if args.preflight:
        if args.out is not None:
            parser.error("--preflight takes only the release directory")
        preflight(args.root)
    elif args.out is None:
        parser.error("provide the output directory for replay")
    else:
        export(args.root, args.out, args.initial)
