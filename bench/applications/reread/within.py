"""Development diagnostic for loop prefetch off/on within one instrumented release."""
import argparse
from collections import defaultdict
import csv
import io
import os
from pathlib import Path
import subprocess

from bench.stamp import paired as stamp, runner as r, schedule
from ..optimization import stats
from ..records import decode, digest, file_hash, require, seal, unseal
from . import build, quick

COMPARISON = "diagnostic-loop"
MODES = {"left": "off", "right": "on"}
CASES = {("labyrinth", 1, "ss", 7): (150, 6), ("labyrinth", 0, "ss", 3): (150, 6),
         ("kmeans", 0, "ss", 3): (2000, 12)}
LOOP = ("loop_prepared", "loop_extensions", "prefetched", "predictions")


def plan():
    [reserve] = [case for case in stamp.diagnostics() if case["engine"] == "ss"]
    groups = [[dict(reserve, pair=dict(comparison=COMPARISON, number=1, side=s)) for s in stamp.SIDES]]
    for cases in schedule.paired_groups("prefetch", 12):
        c = cases[0]
        ms, pairs = CASES.get((c["app"], c["variant"], c["engine"], c["workers"]), (0, 0))
        if c["pair"]["number"] <= pairs:
            groups.append([dict(case, pair=dict(case["pair"], comparison=COMPARISON),
                                series="probe" if ms == 150 else case["series"]) for case in cases])
    require(len(groups) == 49, "incomplete diagnostic plan")
    return groups


def release(root, binary):
    source, path = root/"source.json", binary.with_name("build.json")
    saved = unseal(decode(source.read_bytes()))
    meta = unseal(decode(path.read_bytes()))
    require(saved["archive"] == file_hash(root/"source.tar.gz") and meta["source"] == file_hash(source),
            "changed diagnostic source")
    require(meta["variant"] == "prefetch" and meta["features"] == build.FEATURES["prefetch"]
            and meta["artifacts"]["stm-bench"] == file_hash(binary), "foreign diagnostic release")
    identity = stamp.identity(binary)
    require(meta["identity"] == identity and stamp.features(identity) == meta["features"]
            and identity["binary_sha256"] == meta["artifacts"]["stm-bench"], "wrong diagnostic build")
    return dict(source=meta["source"], build=file_hash(path), identity=identity)


def measure(path, binary, cases, binding, probes):
    record = dict(binding=binding, probes=probes, hashes=[], rows=[])
    expected = binding["release"]["identity"]["binary_sha256"]
    try:
        for case in cases:
            side = case["pair"]["side"]
            op = {"reserve-diagnostic": "diagnose", "probe": "probe"}.get(case["series"], "group")
            require(file_hash(binary) == expected, "changed STAMP binary")
            p = subprocess.run([binary, "stamp", op], input=r.packed(dict(probes=probes, cases=[case])),
                               env=dict(os.environ, EFFECT_STM_DIAGNOSTIC_LOOP=MODES[side]),
                               pass_fds=r.PASS_FDS, capture_output=True, timeout=300)
            require(file_hash(binary) == expected, "changed STAMP binary")
            record["hashes"].append(expected)
            rows = decode(p.stdout) if p.stdout else []
            record["rows"].extend(rows)
            if p.returncode:
                raise r.MeasurementError(f"{op} exited {p.returncode} " + p.stderr.decode(errors="replace")[:2048],
                                         record["rows"])
            require(len(rows) == 1 and rows[0]["case"] == case, "unexpected diagnostic response")
    finally:
        r.seal(path, record)


def diagnostics(rows):
    result = []
    for row in rows:
        side = row["case"]["pair"]["side"]
        counters = row["details"]["reserve"]
        require(all((counters[k] > 0) == (side == "right") for k in LOOP), "unexpected loop activity")
        result.append(dict(side=side, mode=MODES[side], success=row["counts"]["success"],
                           **{k: counters[k] for k in (*LOOP, "revalidate_calls", "revalidate_entries",
                                                      "slot_hits", "scanned_entries")}))
    return result


def pairs(samples):
    result = []
    for axes, (ms, count) in CASES.items():
        key = ("stamp", *axes)
        require(sorted(samples[key]) == list(range(count)), "missing pair")
        for rep in range(count):
            data = samples[key][rep]
            require(all(data.get(k) is not None for k in quick.METRICS)
                    and data["speed"] > 0 and data["p99"] > 0, "missing measurement")
            result.append(dict(zip(stats.KEY, key, strict=True), stamp_ms=ms, pair=rep+1,
                               first=data["first"], **{k: data[k] for k in quick.METRICS},
                               p99_first=data["p99_first"], left_p99_ns=data["left"], right_p99_ns=data["right"]))
    return result


def table(rows):
    stream = io.StringIO()
    writer = csv.DictWriter(stream, tuple(rows[0]), lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
    return stream.getvalue().encode()


def process(root, directory, collect=False):
    binary = root/"bin/prefetch/stm-bench"
    groups = plan()
    info = release(root, binary)
    if collect:
        r.seal(directory/"before.gz", quick.environment())
    else:
        receipt = quick.receipt(directory)
        require("within.json" in receipt, "incomplete diagnostic")
        # The manifest references the completed receipt and is published last.
        del receipt["within.json"]
        require(r.read(directory/"complete.gz") == receipt, "incomplete or changed diagnostic")
    settings = stamp.fixed(r.read(directory/"before.gz"))
    if collect:
        r.seal(directory/"clock.gz", r.invoke("preflight", binary=binary))
    probes = r.read(directory/"clock.gz")
    stamp.check_clock(probes, settings)
    quick.check_probes(probes, settings)
    binding = dict(comparison=COMPARISON, modes=MODES, release=info, plan=digest(groups),
                   builds=dict.fromkeys(stamp.SIDES, info["identity"]), hx90=settings,
                   environment=r.environment(probes))
    samples, inputs, previous = defaultdict(lambda: defaultdict(dict)), {}, 0
    for index, cases in enumerate(groups):
        path = directory/(f"group-{index-1:03d}.gz" if index else "reserve.gz")
        if collect:
            measure(path, binary, cases, binding, probes)
        record = r.read(path)
        require(record["probes"] == probes, "different clock calibration")
        rows = stamp.validate(record, cases, binding, binary)
        for row in rows:
            require(row["details"].get("diagnostic_loop") is (row["case"]["pair"]["side"] == "right"),
                    "wrong diagnostic_loop mode")
        previous = quick.check_times(rows, previous)
        quick.check_input(inputs, rows[0])
        if not index:
            reserve = diagnostics(rows)
            continue
        quick.add_stamp(samples, rows)
        c = cases[0]
        if c["mode"] == "all":
            key = ("stamp", c["app"], c["variant"], c["engine"], c["workers"])
            data = samples[key][c["pair"]["number"]-1]
            data["p99_first"] = c["pair"]["side"]
            for row in rows:
                data[row["case"]["pair"]["side"]] = row["latency"]["all"]["p99"]
    if collect:
        r.seal(directory/"after.gz", quick.environment())
        require(release(root, binary) == info, "changed diagnostic build")
    require(stamp.fixed(r.read(directory/"after.gz")) == settings, "changed HX90 settings")
    outputs = {"pairs.csv": table(pairs(samples)), "reserve.csv": table(reserve)}
    if collect:
        for name, data in outputs.items():
            r.publish(directory/name, data)
        r.seal(directory/"complete.gz", quick.receipt(directory))
    manifest = seal(dict(comparison=COMPARISON, modes=MODES, release=info, plan=binding["plan"],
                         complete=file_hash(directory/"complete.gz"), outputs={k: r.sha(v) for k, v in outputs.items()}))
    if collect:
        r.publish(directory/"within.json", r.packed(manifest) + b"\n")
    else:
        require(decode((directory/"within.json").read_bytes()) == manifest and
                all((directory/k).read_bytes() == data for k, data in outputs.items()), "changed diagnostic output")


def run(root, directory):
    require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
    with r.measurement_lock():
        directory.mkdir(parents=True)
        try:
            process(root, directory, collect=True)
        except (Exception, KeyboardInterrupt) as error:
            r.seal(directory/"failed.gz", dict(error=repr(error)))
            raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("run", "replay"))
    parser.add_argument("root", type=Path)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    (run if args.action == "run" else process)(args.root, args.directory)
    print(COMPARISON, "off/on, 24 pairs", args.directory)


if __name__ == "__main__":
    main()
