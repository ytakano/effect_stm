"""Apply development thresholds to whole paired samples. Keep rechecks separate."""
from collections import defaultdict
import csv
import math
from statistics import median

from bench.applications.records import require
from bench.applications.reread import quick
from bench.applications.optimization import stats
from build import COMBOS


def summarize(rows, options):
    name, stage, n = (options[k] for k in ("comparison", "stage", "pairs"))
    result = {}
    groups = defaultdict(list)
    for row in rows:
        require(row["comparison"] == name and row["stage"] == stage, "wrong experiment side")
        suite, app, idx, method, workers = stats.identity(row)
        key = (suite, app, None if idx == "" else int(idx), method, int(workers))
        groups[key].append(row)
    require(groups.keys() == quick.conditions(stage, options.get("only")), "missing screening condition")
    for key, group in groups.items():
        require(len(group) == n and all(int(r["pair"]) == i+1 and
                r["first"] == ("right" if i%2 else "left") for i, r in enumerate(group)), "wrong pair order")
        record = dict(zip(stats.KEY, key))
        record["pairs"] = n
        for metric in quick.METRICS:
            values = sorted(float(r[metric]) for r in group)
            require(all(math.isfinite(x) and (x > 0 if metric in ("speed", "p99") else abs(x) <= 1)
                        for x in values), "invalid ratio or proportion difference")
            record.update({metric: median(values), metric+"_min": values[0], metric+"_max": values[-1],
                           metric+"_lo": values[2] if n == 12 else "", metric+"_hi": values[-3] if n == 12 else ""})
        result[key] = record
    return result


def misses(record, primary=False):
    problems = []
    for metric in stats.metrics(record):
        direction, target = stats.GUARDS[metric]
        if metric == "speed" and primary:
            target = 1.05
        value = record[metric]
        if (value < target if direction == ">=" else value > target):
            problems.append(metric)
    return problems


def read(root, ident, options):
    directory = root/"quick"/ident
    require(quick.r.read(directory/"complete.gz") == quick.receipt(directory)
            and quick.r.read(directory/"options.gz") == options, "different or unfinished comparison")
    with (directory/"pairs.csv").open(newline="") as stream:
        return summarize(csv.DictReader(stream), options)


def initial(root, stage, name):
    return read(root, f"{stage}-{name}", dict(stage=stage, comparison=name, pairs=6, long=False))


def confirm(root):
    """Collect a common A/A for each union of flagged conditions, never pool with initial trials."""
    for stage in ("main", "guard"):
        aa = initial(root, stage, "aa")
        uncertain = {key for key, item in aa.items() if misses(item)}
        queues = {}
        for name in COMBOS:
            ab = initial(root, stage, name)
            queues[name] = uncertain | {key for key, item in ab.items() if misses(item, stage == "main")}
        for name, keys in [("aa", set().union(*queues.values())), *queues.items()]:
            if keys:
                yield f"check-{stage}-{name}", dict(comparison=name, stage=stage, pairs=12,
                        long=any(k[0] == "stamp" for k in keys), only=[list(k) for k in sorted(keys)])


def decisions(root):
    checks = {(opts["stage"], opts["comparison"]): read(root, ident, opts) for ident, opts in confirm(root)}
    for name in COMBOS:
        for stage in ("main", "guard"):
            aa, ab = initial(root, stage, "aa"), initial(root, stage, name)
            follow = checks.get((stage, name), {})
            for key, first in ab.items():
                sample = follow.get(key, first)
                noise = checks[stage, "aa"][key] if key in follow else aa[key]
                issues = misses(sample, stage == "main")
                unreliable = misses(noise)
                verdict = "hold" if unreliable else "stop" if issues else "advance"
                yield dict(candidate=name, stage=stage, **dict(zip(stats.KEY, key)), pairs=sample["pairs"],
                           initially=" ".join(misses(first, stage == "main")), aa=" ".join(unreliable),
                           issues=" ".join(issues), screen=verdict,
                           **{k: sample[k] for k in quick.METRICS})
