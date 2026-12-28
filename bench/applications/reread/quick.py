"""Screen one read optimization against baseline. These runs do not issue verdicts."""
import argparse
from collections import defaultdict
import csv
import io
from itertools import islice
import os
from pathlib import Path
from statistics import median

from bench.stamp import paired as stamp, runner as r, schedule
from ..optimization import aggregate, paired, short, stats
from ..optimization.environment import check_probes, stamp_interval
from ..records import decode, digest, file_hash, require, seal, unseal
from ..runner import environment
from .build import FEATURES, SCREEN

COMPARISONS = ("aa", *SCREEN)
STAMP = {
    "main": {("labyrinth", 1, "ss", 7)},
    "scaling": {("labyrinth", 1, "ss", n) for n in schedule.WORKERS},
    "short": set(),
    "confirm": {("kmeans", 0, "ss", 3)},
    "guard": {("intruder", 1, "ss", 5), ("kmeans", 0, "ss", 1), ("kmeans", 0, "ss", 3),
              ("labyrinth", 0, "ss-grouped", 3), ("labyrinth", 1, "ss-grouped", 7),
              ("labyrinth", 0, "ss", 3)},
}
SHORT = {("hot-inc", 1), ("private-inc", 1), ("private-inc", 7), ("read8", 1), ("read8", 7)}
PAIRS = range(2, 13, 2)
METRICS = ("speed", "p99", "success", "limit")


def short_cases(stage):
    if stage in ("guard", "short"):
        return SHORT
    if stage == "confirm":
        return {("private-inc", 1), ("private-inc", 7)}
    return set()


def conditions(stage, only=None):
    scope = ({("stamp", *key) for key in STAMP[stage]} |
             {("short", name, None, "ss-grouped", n) for name, n in short_cases(stage)})
    if only is None:
        return scope
    require(isinstance(only, list) and only, "invalid confirmation subset")
    selected = {key for key in scope if ":".join("-" if k is None else str(k) for k in key) in only}
    require(len(selected) == len(only), "invalid confirmation subset")
    return selected


def plans(comparison, stage, pairs, long, only=None):
    require(comparison in COMPARISONS and stage in STAMP and pairs in PAIRS and type(long) is bool,
            "invalid screening plan")
    scope = conditions(stage, only)
    stamp_cases = {k[1:] for k in scope if k[0] == "stamp"}
    groups, blocks = [], {}
    for cases in schedule.paired_groups(comparison, 12):
        c = cases[0]
        if c["pair"]["number"] > pairs:
            break
        if (c["app"], c["variant"], c["engine"], c["workers"]) in stamp_cases:
            groups.append(cases if long else [dict(case, series="probe") for case in cases])
    require(len(groups) == 2*pairs*len(stamp_cases), "missing STAMP group")
    selected = {(k[1], k[4]) for k in scope if k[0] == "short"}
    if selected:
        for name, box in islice(short.schedule(comparison, 12), pairs):
            plan = unseal(box)
            plan["jobs"] = [j for j in plan["jobs"] if j["spec"]["engine"] == "ss-grouped"
                            and (j["spec"]["work"], j["spec"]["workers"]) in selected]
            require(len(plan["jobs"]) == 4*len(selected), "missing short jobs")
            blocks[name+".jsonl"] = seal(plan)
    return groups, blocks


def binaries(paths, comparison, guard):
    builds = {side: stamp.identity(path) for side, path in paths.items()}
    stamp.check_builds(comparison, builds)
    source = paths["left"].parents[2]/"source.json"
    saved = unseal(decode(source.read_bytes()))
    require(saved["archive"] == file_hash(source.with_name("source.tar.gz")), "changed source archive")
    for side, variant in paired.order(comparison, False):
        path = paths[side]
        meta = unseal(decode(path.with_name("build.json").read_bytes()))
        require(meta["source"] == file_hash(source) and meta["variant"] == variant
                and meta["features"] == FEATURES[variant] and meta["identity"] == builds[side]
                and meta["artifacts"]["stm-bench"] == builds[side]["binary_sha256"],
                "foreign release or source")
        if guard:
            builds[side]["short_sha256"] = file_hash(path.with_name("ss_search"))
            require(meta["artifacts"]["ss_search"] == builds[side]["short_sha256"], "foreign short binary")
    return builds


def check_input(inputs, row):
    c, details = row["case"], row["details"]
    key = c["app"], c["variant"], c["seed"] if c["app"] == "intruder" else None
    value = details["input_sha256"], details["units_per_round"]
    require(inputs.setdefault(key, value) == value, "input changed across modes or conditions")


def check_times(rows, previous):
    for row in rows:
        start, end = stamp_interval(row)
        require(previous <= start, "reordered or overlapping STAMP times")
        previous = end
    return previous


def reserve(directory, paths, binding, probes, inputs, collect):
    cases = [case for case in stamp.diagnostics() if case["engine"] == "ss"]
    diagnostics = {}
    previous = 0
    for side, binary in paths.items():
        path = directory/f"reserve-{side}.gz"
        request = dict(probes=probes, cases=cases)
        if collect:
            r.seal(path, r.invoke("diagnose", request, binary=binary))
        rows = r.read(path)
        stamp.check_batch(rows, cases, binding["builds"][side])
        r.invoke("verify", [dict(request, rows=rows)], binary=binary)
        check_input(inputs, rows[0])
        previous = check_times(rows, previous)
        diagnostics[side] = {"ss": rows[0]["details"]}
    comparison = binding["comparison"]
    primary = dict(suite="stamp", app="labyrinth", input=1, method="ss", workers=7)
    require(comparison == "aa" or aggregate.usable(primary, comparison, diagnostics),
            "missing evidence of the selected read optimization")
    return previous


def measure(path, paths, cases, binding, probes):
    record = dict(binding=binding, probes=probes, rows=[], hashes=[])
    try:
        for case in cases:
            side = case["pair"]["side"]
            binary, expected = paths[side], binding["builds"][side]["binary_sha256"]
            require(file_hash(binary) == expected, "changed STAMP binary")
            record["hashes"].append(expected)
            command = "probe" if case["series"] == "probe" else "group"
            record["rows"].extend(r.invoke(command, dict(probes=probes, cases=[case]), binary=binary))
            require(file_hash(binary) == expected, "changed STAMP binary")
    finally:
        # Preserve even an interrupted pair. Only a closed directory can be replayed.
        r.seal(path, record)


def add_stamp(samples, rows):
    c = rows[0]["case"]
    key = ("stamp", c["app"], c["variant"], c["engine"], c["workers"])
    timed = c["mode"] == "none"
    data = aggregate.sample(samples, key, c["pair"]["number"]-1, timed)
    sides = {row["case"]["pair"]["side"]: row for row in rows}
    a, b = sides["left"], sides["right"]
    if timed:
        data.update(first=c["pair"]["side"], speed=stats.ratio(b["rate"], a["rate"]),
                    success=stats.fraction_delta(b["counts"], a["counts"], "success", "units"),
                    limit=stats.fraction_delta(b["counts"], a["counts"], "limits", "calls"))
    else:
        data["p99"] = stats.ratio(b["latency"]["all"]["p99"], a["latency"]["all"]["p99"])


def report(samples, comparison, stage, pairs, only=None):
    stream = io.StringIO()
    writer = csv.writer(stream, lineterminator="\n")
    writer.writerow(("comparison", "stage", *stats.KEY, "pair", "first", *METRICS))
    require(samples.keys() == conditions(stage, only), "wrong screening conditions")
    summaries = []
    for key, trials in sorted(samples.items()):
        require(sorted(trials) == list(range(pairs)), "incomplete pair series")
        values = []
        for rep in range(pairs):
            data = trials[rep]
            if key[0] == "short":
                a, b = ({k: data[s+"_"+k] for k in ("committed", "limits", "calls")} for s in stamp.SIDES)
                data.update(success=stats.fraction_delta(b, a, "committed", "calls"),
                            limit=stats.fraction_delta(b, a, "limits", "calls"))
            row = [data.get(k) for k in METRICS]
            require(None not in row and row[0] > 0 and row[1] > 0, "missing measurement or mode")
            writer.writerow((comparison, stage, *key, rep+1, data["first"], *row))
            values.append(row)
        summaries.append((*key, *(f"{k}={median(v):.6g}" for k, v in zip(METRICS, zip(*values)))))
    return stream.getvalue().encode(), summaries


def receipt(directory):
    return {p.name: file_hash(p) for p in directory.iterdir() if p.name != "complete.gz"}


def process(root, directory, options=None):
    collect = options is not None
    if collect:
        r.seal(directory/"options.gz", options)
    else:
        require(r.read(directory/"complete.gz") == receipt(directory), "incomplete or changed run")
        options = r.read(directory/"options.gz")
    groups, blocks = plans(**options)
    comparison, stage = options["comparison"], options["stage"]
    paths = {s: root/"bin"/v/"stm-bench" for s, v in paired.order(comparison, False)}
    builds = binaries(paths, comparison, bool(blocks))
    if collect:
        r.seal(directory/"before.gz", environment())
    settings = stamp.fixed(r.read(directory/"before.gz"))
    if collect:
        r.seal(directory/"clock.gz", r.invoke("preflight", binary=paths["left"]))
    probes = r.read(directory/"clock.gz")
    stamp.check_clock(probes, settings)
    check_probes(probes, settings)
    binding = dict(comparison=comparison, builds=builds, environment=r.environment(probes),
                   hx90=settings, plan=digest([options, groups, blocks]))
    inputs, samples = {}, defaultdict(lambda: defaultdict(dict))
    previous = 0
    if stage in ("main", "scaling"):
        previous = reserve(directory, paths, binding, probes, inputs, collect)
    for index, cases in enumerate(groups):
        path = directory/f"group-{index:03d}.gz"
        if collect:
            measure(path, paths, cases, binding, probes)
        record = r.read(path)
        require(record["probes"] == probes, "different clock calibration")
        rows = stamp.validate(record, cases, binding, paths["left"])
        check_input(inputs, rows[0])
        previous = check_times(rows, previous)
        add_stamp(samples, rows)
    for name, plan in blocks.items():
        args = root, directory/name, plan, digest(binding), settings
        if collect:
            paired.collect_block(*args, r.PASS_FDS[0])
        rows, retries, start, previous_end = paired.replay_block(*args)
        require(previous <= start, "overlapping short block")
        previous = previous_end
        if retries:
            print(name, f"clock_retries={retries}")
        aggregate.shorts(samples, rows, plan["rep"])
    if collect:
        r.seal(directory/"after.gz", environment())
        require(binaries(paths, comparison, bool(blocks)) == builds, "changed binaries")
    require(stamp.fixed(r.read(directory/"after.gz")) == settings, "changed HX90 settings")
    data, summaries = report(samples, comparison, stage, options["pairs"], options.get("only"))
    if collect:
        r.publish(directory/"pairs.csv", data)
        r.seal(directory/"complete.gz", receipt(directory))
    else:
        require(data == (directory/"pairs.csv").read_bytes(), "different pair summary")
    print(comparison, stage, f'{options["pairs"]} pairs, medians')
    for row in summaries:
        print(*row)


def run(root, directory, **options):
    require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
    with r.measurement_lock():
        directory.mkdir(parents=True)
        try:
            process(root, directory, options)
        except (Exception, KeyboardInterrupt) as error:
            failure = dict(error=repr(error), observations=getattr(error, "observations", []))
            if (directory/"before.gz").exists() and not (directory/"after.gz").exists():
                try:
                    failure["after"] = environment()
                except Exception as exc:
                    failure["snapshot_error"] = repr(exc)
            r.seal(directory/"failed.gz", failure)
            raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    start, replay = commands.add_parser("run"), commands.add_parser("replay")
    for command in (start, replay):
        command.add_argument("root", type=Path)
        command.add_argument("directory", type=Path)
    start.add_argument("--candidate", choices=COMPARISONS, required=True)
    start.add_argument("--stage", choices=STAMP, default="main")
    start.add_argument("--only", action="append", metavar="SUITE:APP:INPUT:METHOD:WORKERS",
                       help="select a condition from this stage, e.g. stamp:labyrinth:1:ss:3 or "
                            "short:read8:-:ss-grouped:1 (repeatable)")
    start.add_argument("--pairs", type=int, choices=PAIRS, default=6)
    start.add_argument("--long", action="store_true", help="measure STAMP for 2 s instead of 150 ms")
    args = parser.parse_args()
    if args.action == "run":
        run(args.root, args.directory, comparison=args.candidate, stage=args.stage, pairs=args.pairs,
            long=args.long, only=args.only)
    else:
        process(args.root, args.directory)


if __name__ == "__main__":
    main()
