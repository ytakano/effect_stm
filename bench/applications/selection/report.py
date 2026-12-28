"""Replay explicit quick blocks and export within-pair measurements.

Pass ROOT OUT followed by one or more [recheck/]STAGE/COMPARISON directories
under ROOT. Use a separate prefix for long runs. OUT must be new.
"""
import argparse
from collections import defaultdict
from datetime import datetime
from math import isfinite
from pathlib import Path
from statistics import median

from bench.applications.optimization import aggregate, control, paired, stats
from bench.applications.records import decode, file_hash, require, unseal
from bench.applications.reread import ordered_results as ordered, quick
from bench.applications.reread.screen_results import rows
from bench.stamp import runner

if __package__:
    from . import run
else:
    import run

FIELDS = (*quick.METRICS, "success_speed",
          *(side+"_"+field for side in ordered.SIDES
            for field in ("rate", "call_p99_ns", "success_rate", "success_fraction")))
KEY = ("block", "phase", "comparison", "stage", "stamp_ms", *stats.KEY)


def outside(row):
    # Even the primary comparison uses the maintenance threshold against 2b.
    return (row["speed"] < .97 or row["p99"] > 1.05 or
            (row["suite"] == "stamp" and (row["success"] < -.01 or row["limit"] > .01)))


def rechecks(medians, comparison, stage, stamp_ms=150):
    """Return --only selectors for either failure in matched initial A/A and A/B blocks."""
    require(comparison in run.COMPARISONS[1:] and stamp_ms in (150, 2000), "invalid recheck request")
    by_side = {"ordered-aa": {}, comparison: {}}
    for row in medians:
        name = row["comparison"]
        if (name not in by_side or row["stage"] != stage or row["phase"] != "initial"
                or int(row["stamp_ms"]) != stamp_ms):
            continue
        key = ordered.selector(tuple(None if row[k] == "" else row[k] for k in stats.KEY))
        require(int(row["pairs"]) == 6 and key not in by_side[name], "duplicate or non-initial condition")
        values = {k: float(row[k]) for k in quick.METRICS}
        require(all(isfinite(v) for v in values.values()), "invalid median")
        by_side[name][key] = outside(dict(values, suite=row["suite"]))
    aa, ab = by_side.values()
    require(aa and aa.keys() == ab.keys(), "missing matched conditions")
    return sorted(key for key in aa if aa[key] or ab[key])


def summarize(samples, count):
    groups = defaultdict(list)
    for row in samples:
        groups[tuple(row[k] for k in KEY)].append(row)
    for key, group in groups.items():
        require(len(group) == count and all(row["pair"] == i+1 and row["first"] == ordered.SIDES[i % 2]
                for i, row in enumerate(group)), "missing, duplicate or reordered pair")
        result = dict(zip(KEY, key), pairs=count)
        for field in FIELDS:
            values = [row[field] for row in group]
            valid = [v for v in values if v is not None]
            require(all(isfinite(v) for v in valid), "non-finite measurement")
            result[field] = median(valid) if valid else None
            if field == "success_speed":
                result["success_speed_n"] = len(valid)
            bounds = stats.interval(values, count) if count == 12 else {}
            for end in ("low", "high"):
                result[field+"_"+end] = bounds.get(end)
        result["outside"] = outside(result)
        yield result


def block(root, directory, inputs):
    name = directory.relative_to(root)
    options = runner.read(directory/"options.gz")
    stage, comparison, n = options["stage"], options["comparison"], options["pairs"]
    phase = "recheck" if "recheck" in name.parts[:-2] else "initial"
    require(name.parts[-2:] == (stage, comparison) and comparison in run.COMPARISONS,
            "directory differs from recorded stage or comparison")
    require(type(n) is int and (phase != "recheck" or n == 12), "invalid recheck length")
    scope = quick.conditions(stage, options.get("only"))
    groups, shorts = quick.plans(**options)
    files = {"options.gz", "clock.gz", "before.gz", "after.gz", "complete.gz", "pairs.csv",
             *shorts, *(f"group-{i:03d}.gz" for i in range(len(groups)))}
    if stage in ("main", "scaling") or (stage == "full" and ordered.PRIMARY in scope):
        files.update({"reserve-left.gz", "reserve-right.gz"})
    require({p.name for p in directory.iterdir()} == files, "missing or extra block files")
    receipt = file_hash(directory/"complete.gz")
    quick.process(root, directory)
    settings = quick.stamp.fixed(runner.read(directory/"before.gz"))
    modes = {}
    for i, cases in enumerate(groups):
        raw = runner.read(directory/f"group-{i:03d}.gz")["rows"]
        require([row["case"] for row in raw] == cases, "wrong STAMP pair")
        for row in raw:
            quick.check_input(inputs, row)
        c = cases[0]
        key = ("stamp", c["app"], c["variant"], c["engine"], c["workers"])
        index = key, c["pair"]["number"], c["mode"]
        require(index not in modes, "duplicate STAMP mode")
        # Keep the observations needed by stamp_pair, dropping per-worker traces.
        modes[index] = {r["case"]["pair"]["side"]: {k: r[k] for k in
                        ("rate", "success_rate", "counts", "latency", "details")} for r in raw}

    short_samples = defaultdict(lambda: defaultdict(dict))
    for filename, plan in shorts.items():
        path = directory/filename
        with path.open("rb") as stream:
            tag = decode(stream.readline())["manifest"]
        # quick.process checked the manifest and clocks. Use the same retry rules
        # to recover both absolute values from the accepted short rows.
        accepted, *_ = paired.replay_block(root, path, plan, tag, settings, clocks=False)
        aggregate.shorts(short_samples, accepted, plan["rep"])

    expected = {(key, i) for key in scope for i in range(1, n+1)}
    samples = []
    for row in rows(directory/"pairs.csv"):
        record = dict(row, block=str(name), phase=phase, stamp_ms=2000 if options["long"] else 150,
                      workers=int(row["workers"]), pair=int(row["pair"]),
                      input=int(row["input"]) if row["input"] else None,
                      **{k: float(row[k]) for k in quick.METRICS})
        key = stats.identity(record), record["pair"]
        require(record["comparison"] == comparison and record["stage"] == stage and key in expected,
                "foreign or duplicate pair")
        expected.remove(key)
        if record["suite"] == "stamp":
            obs, _ = ordered.stamp_pair(record, modes)
        else:
            data = short_samples[key[0]].pop(key[1]-1)
            require(all(data[k] == record[k] for k in ("speed", "p99", "first")), "wrong short pair")
            obs = dict(data, **{s+"_call_p99_ns": data[s+"_p99_ns"] for s in ordered.SIDES})
        samples.append(dict(record, **{k: obs.get(k) for k in FIELDS if k not in record}))
    require(not expected and not modes and not any(short_samples.values()), "incomplete pairs or modes")
    require(receipt == file_hash(directory/"complete.gz") and
            runner.read(directory/"complete.gz") == quick.receipt(directory), "block changed during replay")
    return samples, list(summarize(samples, n)), settings


def export(root, out, directories):
    root, out = Path(root).resolve(), Path(out)
    runner.MEASUREMENT_LOCK = root.parent/"applications/.measurement.lock"
    with runner.measurement_lock():
        run.check_preflight(root)
        finished = datetime.fromisoformat(unseal(decode((root/"preflight.json").read_bytes()))["finished"])
        samples, medians, inputs, seen, windows = [], [], {}, set(), []
        settings = None
        for directory in directories:
            path = (root/directory).resolve()
            records, summaries, current = block(root, path, inputs)
            require(settings is None or settings == current, "different HX90 settings")
            settings = current
            start, end = (datetime.fromisoformat(runner.read(path/(k+".gz"))["utc"]) for k in ("before", "after"))
            require(finished <= start < end, "invalid measurement window")
            windows.append((start, end))
            for row in summaries:
                key = tuple(row[k] for k in KEY if k != "block")
                require(key not in seen, "duplicate block condition")
                seen.add(key)
            samples.extend(records)
            medians.extend(summaries)
        windows.sort()
        require(all(a[1] <= b[0] for a, b in zip(windows, windows[1:])), "overlapping measurement windows")
        require(samples and medians, "missing blocks")
        out.mkdir(parents=True)
        control.write(out/"pairs.csv", samples)
        control.write(out/"medians.csv", medians)
        return medians


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("directories", nargs="+", type=Path)
    args = parser.parse_args()
    export(args.root, args.out, args.directories)
