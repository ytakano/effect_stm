"""Recalculate paired results from verified, portable STAMP and private-counter records."""
import argparse
from collections import defaultdict
import csv
from fractions import Fraction
from pathlib import Path
from statistics import median

from measure import (LAYOUTS, MUTEXES, PROBE_NS, SEEDS, UNITS, check_block, check_builds, check_input, jobs, latency,
                     plans, require, runner, schedule)

POINT = Fraction(1, 100)


def metrics(row, mode):
    c = row["case"]
    if c["app"] == "private-inc":
        require(row["calls"] == 200_000 * c["workers"] and row["elapsed"] > 0
                and row["rate"] == row["calls"] * 1e9 / row["elapsed"], "wrong counter rate")
        if mode == "all":
            require(row["p99"] > 0, "missing private latency")
            return dict(call_p99_ns=row["p99"])
        require(row["p99"] is None, "unexpected latency")
        return dict(rate=row["rate"])
    if c["engine"] == "ss-grouped":
        schedule.check_backend(row)
    totals = row["counts"]
    workers = row["workers"]
    require(len(workers) == c["workers"] and totals["units"] >= totals["success"] > 0
            and totals["calls"] > totals["limits"] >= 0 and totals["rounds"] > 0
            and totals["round_ns"] > 0 and row["sources"] == ["hpet", "hpet"]
            and row["details"]["units_per_round"] == UNITS[c["app"]][c["variant"]], "bad STAMP totals")
    # Only the first worker reports completed rounds. The last checkpoint
    # can fall on either side of a round boundary on different workers.
    size = row["details"]["units_per_round"]
    remainder = totals["units"] - totals["rounds"]*size
    require((-size if len(workers) > 1 else 0) <= remainder <= size, "inconsistent round count")
    for i, w in enumerate(workers):
        counts = w["counts"]
        require(0 <= w["drained_calls"] <= 2**32 - counts["calls"] and w["diagnostic"] is None
                and counts["eligible"] == counts["members"] == counts["leaders"] == 0
                and counts["limits"] <= counts["retried"] <= counts["calls"]
                and counts["retried"]+7*counts["limits"] <= counts["conflicts"]
                <= 7*counts["retried"]+counts["limits"]
                and 0 < w["elapsed_ns"] <= min(w["finish_ns"], PROBE_NS)
                and counts["round_ns"]+counts["reset_ns"] <= w["elapsed_ns"]
                and counts["rounds"] <= counts["round_ns"]
                and bool(counts["rounds"]) == bool(counts["round_ns"])
                and (not i or counts["round_ns"] == counts["reset_ns"] == 0)
                and counts["success"] <= counts["units"]
                and (c["app"] != "intruder" or counts["success"] == counts["units"])
                and all(type(v) is int and v >= 0 for v in counts.values()), "bad worker counts")
        if c["engine"] == "mutex":
            require(counts["attempts"] == counts["conflicts"] == 0, "mutex retry")
        else:
            require(counts["attempts"] - counts["conflicts"] == counts["calls"] - counts["limits"]
                    and (len(workers) > 1 or not counts["conflicts"]), "bad worker retries")
    for key, value in totals.items():
        require(type(value) is int and value >= 0 and value == sum(w["counts"][key] for w in workers),
                f"bad total {key}")
    for key, count in (("rate", "units"), ("success_rate", "success")):
        expected = sum(w["counts"][count] * (1e9 / w["elapsed_ns"]) for w in workers)
        require(abs(row[key] - expected) < 1e-5, "worker rate mismatch")
    latency(row, mode == "request")
    if mode == "request":
        return dict(request_p99_ns=row["latency"]["request"]["p99"])
    if mode == "all":
        return dict(call_p99_ns=row["latency"]["all"]["p99"])
    return dict(rate=row["rate"], speed=totals["rounds"]*row["details"]["units_per_round"]*1e9/totals["round_ns"],
                success_rate=row["success_rate"], success=Fraction(totals["success"], totals["units"]),
                limit=None if c["engine"] == "mutex" else Fraction(totals["limits"], totals["calls"]),
                contended=totals["conflicts"] > 0)


def unpack(data, seen):
    """Validate the frozen schedule before constructing any ratios."""
    builds = data["builds"]
    check_builds(builds)
    samples = defaultdict(lambda: defaultdict(dict))
    previous = data["begin"]
    for i, (plan, block) in enumerate(zip(plans(data["stage"]), data["blocks"], strict=True)):
        if i % 12 == 0:
            calibration = block["calibration"]
        require(block["calibration"] == calibration, "changed calibration")
        previous = check_block(block, plan, builds, previous)
        for arm, run in zip(plan["order"], block["records"], strict=True):
            layout = plan["layout"]
            for case, spec, row in zip(jobs(plan, arm), plan["cases"], run["data"], strict=True):
                require(case == row["case"], "different case")
                check_input(seen, row)
                key = (*spec, layout)
                group = samples[key][arm].setdefault(plan["seed"], {})
                obs = metrics(row, plan["mode"])
                require(group.keys().isdisjoint(obs), "duplicate observation")
                group.update(obs)
    require(previous <= data["finish"], "run past the stage deadline")
    return samples


def compare(left, right):
    require(left.keys() == right.keys() and len(left) == 12, "missing pairs")
    seeds = sorted(left)
    keys = left[seeds[0]].keys()
    require(all(row.keys() == keys for series in (left, right) for row in series.values()), "missing metric")
    result = dict(pairs=len(seeds))
    for key in keys:
        a, b = ([arm[s][key] for s in seeds] for arm in (left, right))
        if key == "contended":
            result["conflict_blocks"] = sum(b)
            continue
        delta = key in ("success", "limit")
        result[f"left_{key}"] = median(a) if None not in a else None
        result[f"right_{key}"] = median(b) if None not in b else None
        if None in a or None in b:
            require(key == "limit" and all(x is None for x in a), "missing measurement")
            result[key] = None
            continue
        values = sorted(y-x if delta else y/x for x, y in zip(a, b, strict=True))
        result[key] = median(values)
        if key in ("speed", "rate", "call_p99_ns", "request_p99_ns"):
            result[f"{key}_third"] = values[2]
            result[f"{key}_tenth"] = values[9]
            lower = key.endswith("_ns")
            result[f"{key}_wins"] = sum(x < 1 if lower else x > 1 for x in values)
    return result


def qualifies(rows):
    require({r["layout"] for r in rows} == set(LAYOUTS) and len(rows) == 3, "missing layouts")
    return (all(r["speed"] > 1.03 and r["success"] >= -POINT and r["conflict_blocks"] >= 6 for r in rows)
            and sum(r["speed_third"] > 1 for r in rows) >= 2)


def summary(data, seen=None):
    stage = data["stage"]
    guard = stage.startswith("guard")
    output = []
    vs_mutex = defaultdict(list)
    for key, arms in sorted(unpack(data, {} if seen is None else seen).items()):
        app, variant, workers, engine, layout = key
        if guard:
            pairs = [("base", "ordered"), ("base", "pair"), ("ordered", "pair")]
            pairs.append(("base", "aa") if "aa" in arms else ("pair-mutex", "pair"))
        else:
            pairs = [*MUTEXES.items(), ("ordered", "pair"), ("ordered-mutex", "pair-mutex")]
        for left, right in pairs:
            stats = compare(arms[left], arms[right])
            row = dict(stage=stage, app=app, variant=variant, workers=workers, engine=engine,
                       layout=layout, left=left, right=right, **stats)
            if not guard and MUTEXES.get(left) == right:
                vs_mutex[key[:-1], right].append(row)
            if left not in MUTEXES:
                # Issue 43 uses reset-inclusive throughput. Issue 44 uses completed rounds.
                speed = stats["rate" if guard else "speed"]
                row["within_bounds"] = (speed >= 0.97 and stats["call_p99_ns"] <= 1.05
                                        and stats.get("success", 0) >= -POINT and stats.get("limit", 0) <= POINT)
            output.append(row)
    eligible = {k: qualifies(rows) for k, rows in vs_mutex.items()}
    for row in output:
        if not guard:
            key = tuple(row[k] for k in ("app", "variant", "workers", "engine"))
            row["eligible"] = any(eligible[key, a] for a in ("ordered", "pair"))
            row["pair_eligible"] = eligible[key, "pair"]
    return output


def write(path, rows):
    fields = list(dict.fromkeys(k for row in rows for k in row))
    with path.open("x", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=fields, lineterminator="\n")
        writer.writeheader()
        for row in rows:
            writer.writerow({k: float(v) if isinstance(v, Fraction) else v for k, v in row.items()})


def check_stage(data, stage, reference, previous):
    require(data["stage"] == stage and previous <= data["begin"] < data["finish"],
            "foreign, overlapping or reordered stage")
    require(all(data[key] == reference[key] for key in ("builds", "environment", "machine", "clock")),
            "comparison environment changed")
    return data["finish"]


def report(source, destination):
    destination.mkdir(parents=True)
    reference = None
    previous = 0
    seen = {}
    for stage in SEEDS:
        path = source/f"{stage}.json.gz"
        data = runner.read(path)
        if not reference:
            reference = data
        previous = check_stage(data, stage, reference, previous)
        rows = summary(data, seen)
        write(destination/f"{stage}.csv", rows)
        outside = [r for r in rows if r.get("within_bounds") is False]
        print(stage, len(rows), "comparisons,", len(outside), "outside,", data["rejected"], "rejected blocks")
    write(destination/"sizes.csv", [dict(build=name, layout=layout, binary=record["stm-bench"], **record["sizes"])
          for name, entry in reference["builds"].items() for layout, record in entry["layouts"].items()])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    report(args.source, args.destination)
