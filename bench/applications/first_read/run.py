"""Collect one fixed stage in a new directory, or replay all saved evidence."""
import argparse
import gzip
import os
from pathlib import Path
import subprocess
import sys

from bench.stamp import runner
from ..optimization import environment
from ..records import digest, encode, file_hash, fixed, require
from ..runner import environment as snapshot
from . import batch, design, observe, pmu, release


def scripts():
    paths = ["batch.py", "design.py", "release.py", "observe.py", "pmu.py", "run.py", "protocol.md"]
    names = [release.HERE / p for p in paths]
    names += [Path(p).resolve() for p in [
        "bench/stamp/runner.py", "bench/stamp/paired.py", "bench/stamp/schedule.py",
        "bench/stamp/audit.py", "bench/hx90.py", "bench/hx90_snapshot.py",
        "bench/applications/runner.py", "bench/applications/records.py",
        "bench/applications/optimization/environment.py", "bench/applications/optimization/paired.py",
    ]]
    return {str(p.relative_to(Path.cwd())): file_hash(p) for p in names}


def receipt(directory):
    return {p.name: file_hash(p) for p in directory.iterdir() if p.name != "complete.gz"}


def input_check(seen, spec, sample):
    if spec["suite"] != "stamp":
        return
    seed = spec["seed"] if spec["app"] in ("intruder", "vacation") else None
    key = spec["app"], spec["variant"], seed
    value = sample["input_sha256"]
    require(seen.setdefault(key, value) == value, "different STAMP input")


def attempt(driver, root, plan, probes, build, raw, collect, seen, intervals):
    results = []
    spec = plan["specs"] if driver is batch else plan["spec"]
    suite = "stamp" if driver is batch else spec["suite"]
    for i, arm in enumerate(plan["order"]):
        if collect:
            release.verify_binary(root, build, suite)
            raw.append(driver.run(root, spec, arm, probes))
            release.verify_binary(root, build, suite)
        row = raw[i]
        require(not intervals or intervals[-1][1] <= row["start"], "trial order changed")
        require(row["start"] < row["end"], "invalid process interval")
        intervals.append((row["start"], row["end"]))
        try:
            sample = driver.check(root, spec, arm, probes, build, row)
        except observe.ClockError:
            require(i+1 == len(raw), "measurement continued after clock error")
            return None
        if driver is batch:
            for case, item in zip(spec, sample, strict=True):
                input_check(seen, case, item)
            results.append([dict(arm=arm, **item) for item in sample])
        else:
            input_check(seen, spec, sample)
            results.append(dict(arm=arm, **sample))
    require(len(results) == len(raw) == len(plan["order"]), "missing or extra trial")
    return results


def block(directory, index, plan, token, driver, root, probes, build, collect, seen, intervals):
    for retry in range(10):
        path = directory/f"block-{index:04}-{retry}.gz"
        label = dict(token=token, index=index, plan=plan, retry=retry)
        if collect:
            raw = []
        else:
            stored = runner.read(path)
            raw = stored.pop("raw")
            require(stored == label, "foreign trial")
        try:
            results = attempt(driver, root, plan, probes, build, raw, collect, seen, intervals)
        finally:
            if collect:
                runner.seal(path, dict(label, raw=raw))
        if results is not None:
            return dict(plan=plan, retries=retry, results=results)
    raise RuntimeError("persistent clock failures")


def process(root, directory, config=None):
    collect = config is not None
    if collect:
        directory.mkdir(parents=True)
    else:
        require(receipt(directory) == runner.read(directory/"complete.gz"), "data changed or interrupted")
        header = runner.read(directory/"header.gz")
        config = header["config"]
    study, stage, blocks = config["study"], config["stage"], config["blocks"]
    driver = {"pmu": pmu, "screen": batch}.get(stage, observe)
    schedule = list((design.batches if driver is batch else design.schedule)(study, stage, blocks))
    release_info = release.checked(root, study)
    build = release_info["build"]
    if collect:
        before = snapshot()
        probes = runner.invoke("preflight", binary=root/"bin/ordered/stm-bench")
        perf = subprocess.check_output(["perf", "--version"], text=True).strip() if driver is pmu else None
        header = dict(before=before, probes=probes, scripts=scripts(), release=release_info, config=config,
                      schedule=digest(schedule), python=sys.version, perf=perf)
        runner.seal(directory/"header.gz", header)
    probes, before = header["probes"], header["before"]
    require(header["schedule"] == digest(schedule) and header["release"] == release_info,
            "schedule or measurement binary differs")
    settings = fixed(before)
    environment.check_probes(probes, settings)
    token = digest(header)
    seen, intervals, table = {}, [], []
    retries, attempts = 0, []
    for i, plan in enumerate(schedule):
        item = block(directory, i, plan, token, driver, root, probes, build, collect, seen, intervals)
        retries += item["retries"]
        if driver is batch:
            for j, spec in enumerate(plan["specs"]):
                row = dict(block=plan["block"], order=plan["order"], spec=spec)
                table.append(dict(plan=row, retries=item["retries"], results=[arm[j] for arm in item["results"]]))
        else:
            table.append(item)
        attempts.append(item["retries"]+1)
        if (i+1) % (1 if driver is batch else len(design.conditions(stage))) == 0:
            print(root.name, stage, f"{i+1}/{len(schedule)}", retries,
                  "clock retries", flush=True)
    if collect:
        runner.seal(directory/"after.gz", snapshot())
        require(header["scripts"] == scripts(), "controller changed during measurement")
    after = runner.read(directory/"after.gz")
    environment.disjoint(intervals)
    evidence = environment.summary(study, stage, blocks, settings, [(before, after)], intervals)
    require(release.checked(root, study) == release_info, "release changed")
    info = dict(study=study, stage=stage, blocks=blocks, layout=root.name, header=token,
                binary=build["binary_sha256"], short=build["short_sha256"], source=build["source_sha256"],
                perf=header["perf"], environment=evidence, results=table)
    payload = gzip.compress((encode(info)+"\n").encode(), compresslevel=9, mtime=0)
    dest = directory/"verified.json.gz"
    if collect:
        runner.publish(dest, payload)
        runner.seal(directory/"complete.gz", receipt(directory))
    else:
        require(gzip.decompress(dest.read_bytes()) == gzip.decompress(payload), "verified results differ")
    expected = {"header.gz", "after.gz", "verified.json.gz", "complete.gz"}
    expected.update(f"block-{i:04}-{r}.gz" for i, count in enumerate(attempts) for r in range(count))
    require(expected == {p.name for p in directory.iterdir()}, "unexpected or missing evidence")
    return info


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path)
    cli.add_argument("directory", type=Path)
    cli.add_argument("--stage", choices=["pilot", "pmu", "synth", "screen", "contend"])
    cli.add_argument("--study", choices=design.ARMS, default="single")
    cli.add_argument("--blocks", choices=(4, 6, 12, 24), type=int, default=12)
    opt = cli.parse_args()
    require("EFFECT_STM_TRIAL" not in os.environ and "FIRST_PERF_DIR" not in os.environ, "unset trial flags")
    root = opt.root.resolve()
    if opt.stage is None:
        process(root, opt.directory)
        return
    require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
    if "STM_STUDY_ROOT" in os.environ:
        runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
    with runner.measurement_lock():
        process(root, opt.directory, dict(stage=opt.stage, study=opt.study, blocks=opt.blocks))


if __name__ == "__main__":
    main()
