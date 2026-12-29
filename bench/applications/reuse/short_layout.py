"""One-worker throughput across relinks, independent of the regression matrix."""
import argparse
from collections import defaultdict
import csv
import os
from pathlib import Path
import re
from statistics import median
import sys

if __package__:
    from . import confirm
else:
    import confirm
    sys.path.append(str(confirm.HERE.parents[2]))

from bench.applications.records import decode, encode, file_hash, fixed, require, seal, unseal

LAYOUTS = ("original", "normal", "layout17", "layout43")
CASES = ("hot-inc", "private-inc", "read8")
VARIANTS = ("ordered", "phase", "matched", "control")
PAIRS = (("ordered", "control"), ("ordered", "phase"), ("ordered", "matched"), ("phase", "matched"))
COLUMNS = ("layout", "case", "block", "order", "retries", "left", "right", "first", "left_ns", "right_ns", "speed")
SUMMARY = ("layout", "case", "left", "right", "speed", "wins")
SETTINGS = dict(controller=0, cpu=2, workers=1, calls=200_000, engine="ss", mode="none", blocks=16)


def schedule():
    forward = [tuple(VARIANTS[(i + k) % 4] for i in (0, 1, 3, 2)) for k in range(4)]
    for block, order in enumerate((forward + [o[::-1] for o in forward]) * 2):
        i, j = block % len(LAYOUTS), block % len(CASES)
        for layout in LAYOUTS[i:] + LAYOUTS[:i]:
            for case in CASES[j:] + CASES[:j]:
                yield layout, case, block, order


def tables(groups):
    rows, samples = [], defaultdict(list)
    for (layout, case, block, order), (retries, times) in zip(schedule(), groups, strict=True):
        require(0 <= retries <= 8 and all(type(t) is int and t > 0 for t in times.values()), "invalid trial")
        for left, right in PAIRS:
            first = "left" if order.index(left) < order.index(right) else "right"
            speed = times[left] / times[right]
            samples[layout, case, left, right].append(speed)
            rows.append((layout, case, block, " ".join(order), retries, left, right,
                         first, times[left], times[right], speed))
    medians = [(*k, median(v), sum(x > 1 for x in v)) for k, v in samples.items()]
    return {"blocks.csv": confirm.render(COLUMNS, rows), "medians.csv": confirm.render(SUMMARY, medians)}


def from_csv(path):
    with path.open(newline="") as stream:
        rows = csv.DictReader(stream)
        for _ in schedule():
            times = {}
            for left, right in PAIRS:
                row = next(rows, None)
                require(row is not None, "missing comparison")
                times[left], times[right] = int(row["left_ns"]), int(row["right_ns"])
            yield int(row["retries"]), times


def from_raw(path):
    end = 0
    with path.open() as stream:
        for layout, case, block, order in schedule():
            for retry in range(9):
                times = {}
                for name in order:
                    item = decode(next(stream, ""))
                    row = item.pop("row")
                    plan, i = trial(layout, case, block, order, name)
                    require(item == dict(layout=layout, case=case, block=block, retry=retry, variant=name)
                            and row["job"] == plan["jobs"][i] and row["id"] == f'{plan["checksum"]}:{i}'
                            and end <= row["start"] < row["end"], "wrong raw trial")
                    end = row["end"]
                    if row["code"] == 0:
                        times[name] = row["data"]["elapsed_ns"]
                if len(times) == 4:
                    yield retry, times
                    break
            else:
                raise ValueError("missing valid quartet")
        require(not stream.read(), "extra raw trials")


def check_builds(builds):
    require(set(builds) == set(LAYOUTS) and builds["original"] == builds["normal"], "wrong normal relink")
    for hashes in builds.values():
        require(set(hashes) == set(VARIANTS[:-1]) and len(set(hashes.values())) == 3
                and all(re.fullmatch("[0-9a-f]{64}", h) for h in hashes.values()), "wrong binary hashes")
    for variant in VARIANTS[:-1]:
        require(len({builds[k][variant] for k in LAYOUTS[1:]}) == 3, "duplicate layout")


def check(output):
    record = unseal(decode((output / "provenance.json").read_bytes()))
    require(record["settings"] == SETTINGS and record["driver"] == file_hash(__file__), "wrong study")
    check_builds(record["binaries"])
    raw = output / "raw.jsonl"
    expected = tables(from_raw(raw) if raw.exists() else from_csv(output / "blocks.csv"))
    for name, data in expected.items():
        require((output / name).read_bytes() == data, f"changed {name}")
    require(set(record["files"]) == {*expected, "raw.jsonl"}, "wrong file list")
    for name, digest in record["files"].items():
        path = output / name
        require(re.fullmatch("[0-9a-f]{64}", digest) and
                ((name == "raw.jsonl" and not path.exists()) or file_hash(path) == digest), "changed data")


def identity(build, modules):
    return dict(settings=SETTINGS, driver=file_hash(__file__),
                sources={m.__name__: file_hash(m.__file__) for m in modules},
                binaries={layout: {v: file_hash(build / layout / "bin" / v / "ss_search")
                                   for v in VARIANTS[:-1]} for layout in LAYOUTS})


def trial(layout, case, block, order, name):
    binary = "ordered" if name == "control" else name
    comparison = "ordered-aa" if binary == "ordered" else binary
    spec = dict(work=case, engine="ss", mode="none", workers=1)
    jobs = [dict(side=side, variant=v, rep=block, spec=spec)
            for side, v in (("left", "ordered"), ("right", binary))]
    plan = seal(dict(stage="short", comparison=comparison, layout=layout, order=order, jobs=jobs))
    return plan, int(name != "ordered")


def collect(build, raw, paired, fd):
    verified = defaultdict(list)
    end = 0
    for layout, case, block, order in schedule():
        for retry in range(9):
            rows, valid = {}, True
            for name in order:
                require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
                plan, i = trial(layout, case, block, order, name)
                row = paired.short(build / layout, plan, i, fd)
                raw.write(encode(dict(layout=layout, case=case, block=block, retry=retry,
                                      variant=name, row=row)) + "\n")
                require(end <= row["start"] < row["end"], "overlapping trials")
                end = row["end"]
                if not paired.check_short(plan, i, row):
                    valid = False
                rows[name] = row
            if valid:
                verified[layout].extend(rows.values())
                yield retry, {v: r["data"]["elapsed_ns"] for v, r in rows.items()}
                break
        else:
            raise ValueError("too many clock failures")
    for layout, rows in verified.items():
        paired.verify_clocks(build / layout, dict(stage="short", jobs=[r["job"] for r in rows]), rows)


def run(build, output):
    from bench.applications.optimization import paired
    from bench.stamp import runner, schedule as stamp

    require(Path(paired.__file__).resolve() == Path.cwd() / "bench/applications/optimization/paired.py"
            and getattr(stamp, "REUSE", {}).get("matched") == ("ordered", "matched")
            and paired.CALLS == SETTINGS["calls"] and paired.matrix.CPUS[0] == SETTINGS["cpu"],
            "run with the phase screen source on PYTHONPATH")
    runner.MEASUREMENT_LOCK = Path(os.environ["REUSE_ROOT"]).resolve() / "results/applications/.measurement.lock"
    modules = paired, runner, stamp, confirm
    with runner.measurement_lock():
        before = identity(build, modules)
        check_builds(before["binaries"])
        settings = fixed(paired.environment())
        output.mkdir(parents=True)
        with (output / "raw.jsonl").open("x") as raw:
            results = tables(collect(build, raw, paired, runner.PASS_FDS[0]))
        require(fixed(paired.environment()) == settings and os.sched_getaffinity(0) == {0}
                and identity(build, modules) == before, "changed environment, source or binary")
    for name, data in results.items():
        (output / name).write_bytes(data)
    files = {name: file_hash(output / name) for name in (*results, "raw.jsonl")}
    record = seal(dict(before, environment=settings, files=files))
    (output / "provenance.json").write_text(encode(record) + "\n")
    check(output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    live = commands.add_parser("run")
    live.add_argument("build", type=Path)
    live.add_argument("output", type=Path)
    commands.add_parser("check").add_argument("output", type=Path)
    args = parser.parse_args()
    if args.command == "run":
        run(args.build, args.output)
    else:
        check(args.output)
