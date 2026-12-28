"""Check short-run maintenance using report.py medians from a single release."""
import argparse
from collections import Counter, defaultdict
import csv
import json
from math import isfinite
from pathlib import Path

from bench.applications.optimization import stats
from bench.applications.records import require
from bench.applications.reread import quick

if __package__:
    from . import report
else:
    import report

AA = "ordered-aa"
STAGES = ("main", "guard", "vacation", "full")
CANDIDATES = ("adaptive", "static")
VALUES = tuple(k+s for k in quick.METRICS for s in ("", "_low", "_high"))


def read(path):
    with path.open(newline="") as stream:
        reader = csv.DictReader(stream, strict=True)
        columns = reader.fieldnames or []
        required = {*report.KEY, *VALUES, "outside", "pairs"}
        require(len(columns) == len(set(columns)) and required <= set(columns), "invalid medians header")
        for row in reader:
            require(None not in row and None not in row.values(), "wrong number of columns")
            yield row


def validate(row):
    phase = row["phase"]
    path = Path(row["block"])
    require(not path.is_absolute() and ".." not in path.parts
            and path.parts[-2:] == (row["stage"], row["comparison"])
            and phase == ("recheck" if "recheck" in path.parts[:-2] else "initial")
            and row["pairs"] == ("12" if phase == "recheck" else "6"), "wrong block, phase or pair count")
    values = {}
    for field in quick.METRICS:
        names = [field+"_low", field, field+"_high"]
        if phase == "initial":
            require(not row[names[0]] and not row[names[2]], "unexpected six-pair interval")
            names = [field]
        nums = [float(row[k]) for k in names]
        require(all(isfinite(x) and (x > 0 if field in ("speed", "p99") else -1 <= x <= 1) for x in nums)
                and nums == sorted(nums), f"invalid {field} median or interval")
        values.update(zip(names, nums, strict=True))
    outside = report.outside(dict(values, suite=row["suite"]))
    require(str(outside) == row["outside"], "inconsistent threshold flag")
    return dict(row, **values, outside=outside)


def analyze(path, stages, candidates, *, decide=False):
    for names, choices in ((stages, STAGES), (candidates, CANDIDATES)):
        require(names and len(names) == len(set(names)) and set(names) <= set(choices), "invalid selection")
    require(set(stages) <= quick.STAMP.keys(), "run with the isolated source on PYTHONPATH")
    # Match each CSV field exactly. Only short transactions have an empty input.
    scopes = {stage: {tuple("" if v is None else str(v) for v in key): report.ordered.selector(key)
                      for key in quick.conditions(stage)} for stage in stages}
    index = defaultdict(dict)
    for row in read(path):
        stage, name, phase = row["stage"], row["comparison"], row["phase"]
        if stage not in stages or row["stamp_ms"] == "2000":
            continue
        # A hidden candidate's initial failure can explain a shared A/A recheck.
        if name not in (AA, *candidates) and not (phase == "initial" and name in CANDIDATES):
            continue
        condition = stats.identity(row)
        require(row["stamp_ms"] == "150" and condition in scopes[stage], "foreign duration or condition")
        selector = scopes[stage][condition]
        group = index[stage, phase, name]
        require(selector not in group, "duplicate condition")
        group[selector] = validate(row)
    plan, decisions = {}, []
    for stage in stages:
        initial = []
        scope = set(scopes[stage].values())
        for name in (AA, *candidates):
            group = index[stage, "initial", name]
            require(group.keys() == scope, f"incomplete initial {stage}/{name}")
            initial.extend(group.values())
        needed = {name: report.rechecks(initial, name, stage) for name in candidates}
        plan[stage] = {AA: sorted(set().union(*needed.values())), **needed}
        for name, selectors in plan[stage].items():
            actual = index[stage, "recheck", name].keys()
            allowed = set(selectors)
            if name == AA:
                for other in set(CANDIDATES) - set(candidates):
                    group = index[stage, "initial", other]
                    if group.keys() == scope:
                        allowed.update(key for key, row in group.items() if row["outside"])
            require(actual <= allowed and (not decide or set(selectors) <= actual),
                    f"unexpected or missing rechecks for {stage}/{name}")
        if decide:
            for name in candidates:
                for key in sorted(index[stage, "initial", name]):
                    phase = "recheck" if key in needed[name] else "initial"
                    decisions.append(decision(index, stage, name, key, phase))
    return decisions if decide else plan


def decision(index, stage, name, key, phase):
    aa = index[stage, "recheck", AA].get(key, index[stage, "initial", AA][key])
    ab = index[stage, phase, name][key]
    verdict = "hold" if aa["outside"] else "outside" if ab["outside"] else "pass"
    result = {k: ab[k] for k in (*report.KEY, "pairs")}
    result.update(aa_block=aa["block"], aa_phase=aa["phase"], aa_pairs=aa["pairs"], verdict=verdict)
    for prefix, side, row in (("aa_", AA, aa), ("", name, ab)):
        first = index[stage, "initial", side][key]
        result.update({"initial_"+prefix+k: first[k] for k in (*quick.METRICS, "outside")})
        result.update({prefix+k: row[k] for k in (*VALUES, "outside")})
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("medians", type=Path)
    sub = parser.add_subparsers(dest="action", required=True)
    for action in ("plan", "decide"):
        cmd = sub.add_parser(action)
        if action == "decide":
            cmd.add_argument("out", type=Path)
        cmd.add_argument("--stages", nargs="+", choices=STAGES, required=True)
        cmd.add_argument("--candidates", nargs="+", choices=CANDIDATES, required=True)
    args = parser.parse_args(argv)
    decide = args.action == "decide"
    result = analyze(args.medians, args.stages, args.candidates, decide=decide)
    if decide:
        with args.out.open("x", newline="") as stream:
            writer = csv.DictWriter(stream, tuple(result[0]), lineterminator="\n")
            writer.writeheader()
            writer.writerows(result)
        result = {name: Counter(r["verdict"] for r in result if r["comparison"] == name)
                  for name in args.candidates}
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
