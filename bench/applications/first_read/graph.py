"""Replay Bayes and Yada through four combine backends, without DSL hints."""
import argparse
import csv
import gzip
from itertools import combinations, product
import os
from pathlib import Path
import re
import subprocess
import time

from bench.stamp import runner
from ..records import decode, encode, file_hash, fixed, integer, require, seal, unseal
from ..runner import environment
from ..selection.graph.trials import CONDITIONS, COUNTERS
from . import calls, design, series, tables


HERE = Path(__file__).resolve().parent
DIAGNOSTICS = HERE.parent/"reuse/data/phase/normal/diagnostics.csv"
OPPORTUNITIES = HERE/"data/opportunities.csv"
BUILD = "read_graph.build.json"
EXTERNS = ("stm_spi", "stm_backends", "sha2")
ARMS = ("ordered", "matched", "both", "tail")
LABELS = dict(zip(design.ARMS["single"], ARMS, strict=True))
ROUNDS = {"bayes-small": 512, "bayes-large": 16, "yada-small": 2, "yada-large": 1}


def source():
    return subprocess.check_output(["patch", "-s", "--batch", "--fuzz=0", "-o", "-",
                                    HERE.parent/"selection/graph/replay.rs", HERE/"graph.patch"])


def build_inputs(root):
    deps = root/"build/release/deps"
    return dict(source=runner.sha(source()), stamp=file_hash(root/"stm-bench.json"),
                linker=file_hash(root/"cc"),
                dependencies={p.name: file_hash(p) for p in deps.iterdir() if p.suffix in (".rlib", ".so")})


def check_build(build):
    sha = series.sha256
    require(set(build) == {"source", "stamp", "linker", "dependencies", "link"}
            and build["source"] == runner.sha(source()) and sha(build["stamp"])
            and sha(build["linker"]), "wrong graph build or source")
    deps, link = build["dependencies"], build["link"]
    require(isinstance(deps, dict) and all(re.fullmatch(r"lib\w+-[a-f0-9]+\.(rlib|so)", k) and sha(v)
                                          for k, v in deps.items()), "invalid dependencies")
    require(set(link) == {"inputs", "outputs"} and isinstance(link["inputs"], list)
            and link["inputs"] and all(map(sha, link["inputs"]))
            and isinstance(link["outputs"], dict) and set(link["outputs"]) == set(design.LAYOUTS)
            and all(map(sha, link["outputs"].values()))
            and len(set(link["outputs"].values())) == len(design.LAYOUTS), "invalid graph link")
    for name in EXTERNS:
        require(sum(k.startswith(f"lib{name}-") and k.endswith(".rlib") and v in link["inputs"]
                    for k, v in deps.items()) == 1, f"missing or ambiguous linked {name}")


def linked(root):
    build = dict(build_inputs(root), link=decode((root/"read_graph.json").read_bytes()))
    check_build(build)
    for layout, expected in build["link"]["outputs"].items():
        calls.verified(root/layout, "combine")
        require(file_hash(root/layout/"bin/ordered/read_graph") == expected, "wrong graph binary")
    return build


def compile_graph(root):
    require(not (root/BUILD).exists(), "graph build already exists")
    before = build_inputs(root)
    code = source()
    require(before["source"] == runner.sha(code), "graph source changed")
    deps = root/"build/release/deps"
    stamp = decode((root/"stm-bench.json").read_bytes())
    cmd = ["rustc", "+stable", "--edition=2024", "-O", "-D", "warnings",
           "--crate-name", "read_graph", "-L", f"dependency={deps}"]
    for name in EXTERNS:
        lib, = [p for p in deps.glob(f"lib{name}-*.rlib") if before["dependencies"][p.name] in stamp["inputs"]]
        cmd += ["--extern", f"{name}={lib}"]
    test, binary = root/"build/test_graph", root/"build/read_graph"
    subprocess.run([*cmd, "--test", "-", "-o", test], input=code, check=True)
    subprocess.run([test], check=True)
    require(before == build_inputs(root), "graph inputs changed during tests")
    subprocess.run([*cmd, "-C", f"linker={root/'cc'}", "-", "-o", binary], input=code, check=True)
    build = linked(root)
    require(build == dict(before, link=build["link"])
            and file_hash(binary) == build["link"]["outputs"]["normal"], "graph build changed")
    with (root/BUILD).open("x") as stream:
        stream.write(encode(seal(build))+"\n")


def identity(root):
    record = decode((root/BUILD).read_bytes())
    require(unseal(record) == linked(root), "graph release changed")
    return record


def references():
    """Derive each arm's one-lap counters from the previous normal-mode SPI trials."""
    with OPPORTUNITIES.open() as stream:
        rows = [r for r in csv.DictReader(stream) if r["case"] in ROUNDS]
    profiles = {r["case"]: r for r in rows}
    require(len(rows) == len(ROUNDS) and profiles.keys() == ROUNDS.keys(), "wrong graph profiles")
    expected = {}
    with DIAGNOSTICS.open() as stream:
        for r in csv.DictReader(stream):
            case, mapping, arm = r["case"], r["mapping"], r["variant"]
            if (case, mapping) not in CONDITIONS or arm not in ("ordered", "matched"):
                continue
            key = case, mapping, arm
            profile = profiles[case]
            sha = profile[f"{mapping}_sha256"]
            require(key not in expected and r["mode"] == "normal" and r["rounds"] == "1"
                    and series.sha256(sha) and all(r[k] == profile[k] for k in
                    ("transactions", "slot_first", "slot_hits", "cas_attempts", "finalize")),
                    f"inconsistent graph reference {key}")
            values = {k: int(r[k]) for k in COUNTERS | {"transactions", "checksum"}}
            expected[key] = dict(input_sha256=sha, **values)
    for case, mapping in CONDITIONS:
        ordered, matched = (expected[case, mapping, arm] for arm in ("ordered", "matched"))
        require(ordered["checksum"] == matched["checksum"], "inconsistent graph checksum")
        profile = profiles[case]
        delta = int(profile["tail_hit_comparisons"]) - int(profile["both_hit_comparisons"])
        expected[case, mapping, "both"] = matched
        expected[case, mapping, "tail"] = dict(matched, pending=matched["pending"]+delta,
                                             scanned_entries=matched["scanned_entries"]+delta)
    return expected


def jobs():
    for block in range(13):
        for j, k in product(range(len(CONDITIONS)), range(len(design.LAYOUTS))):
            i = (j + block) % len(CONDITIONS)
            layout = (k + block) % len(design.LAYOUTS)
            case, mapping = CONDITIONS[i]
            order = design.arms_order("single", block-1, i+layout) if block else design.ARMS["single"]
            for label in order:
                yield dict(case=case, mapping=mapping, layout=design.LAYOUTS[layout], arm=LABELS[label],
                           mode="time" if block else "diag", rounds=ROUNDS[case] if block else 1, block=block)


def check(job, row, refs, duration):
    ref = refs[job["case"], job["mapping"], job["arm"]]
    expected = dict(trial=job["arm"], mode=job["mode"], rounds=job["rounds"], **ref)
    if job["mode"] == "time":
        for k in COUNTERS:
            del expected[k]
        elapsed = row["elapsed_ns"]
        require(integer(elapsed) and 0 < elapsed <= duration, "invalid graph duration")
        expected.update(elapsed_ns=elapsed)
    require(encode(expected) == encode(row), f"wrong graph result {job}: {row}")


def report(samples):
    refs, times = references(), {}
    previous = 0
    for job, result in zip(jobs(), samples, strict=True):
        require(set(result) == {"job", "row", "start", "end"}
                and encode(result["job"]) == encode(job), "out-of-order graph result")
        start, end, row = result["start"], result["end"], result["row"]
        require(integer(start) and integer(end) and previous <= start < end < 2**64, "overlap")
        previous = end
        check(job, row, refs, end-start)
        if job["mode"] == "time":
            times[job["layout"], job["case"], job["mapping"], job["arm"], job["block"]] = row["elapsed_ns"]
    results = []
    for layout, (case, mapping), (left, right) in product(design.LAYOUTS, CONDITIONS, combinations(ARMS, 2)):
        row = dict(layout=layout, case=case, mapping=mapping, left=left, right=right, n=12)
        ratios = [times[layout, case, mapping, left, i]/times[layout, case, mapping, right, i]
                  for i in range(1, 13)]
        tables._estimate(row, "speed", ratios)
        row["speed_wins"] = sum(x > 1 for x in ratios)
        results.append(row)
    return tables.csv_bytes(results)


def collect(root, output, inputs):
    require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
    output.mkdir(parents=True)
    build, refs = identity(root), references()
    before = environment()
    fixed(before)
    samples = []
    for job in jobs():
        layout = job["layout"]
        exe = root/layout/"bin/ordered/read_graph"
        require(file_hash(exe) == build["link"]["outputs"][layout], "graph binary changed")
        path = inputs/f"{job['case']}.{job['mapping']}.bin"
        cmd = ["taskset", "-c", str(series.WORKER), exe, path, job["arm"], job["mode"], str(job["rounds"])]
        start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        child = subprocess.run(cmd, capture_output=True, timeout=60, check=True, pass_fds=runner.PASS_FDS)
        end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        require(not child.stderr, f"unexpected stderr {child.stderr[:200]}")
        row = decode(child.stdout)
        check(job, row, refs, end-start)
        samples.append(dict(job=job, start=start, end=end, row=row))
    after = environment()
    summary = series.machine_summary(before, after)
    series.check_machine(summary)
    require(build == identity(root), "release changed")
    runner.seal(output/"machine.gz", [before, after])
    data = runner.packed(seal(dict(build=build, samples=samples, environment=summary,
                                   machine_sha256=file_hash(output/"machine.gz"))))
    runner.publish(output/"samples.json.gz", gzip.compress(data, mtime=0))
    runner.publish(output/"comparisons.csv", report(samples))


def verify(directory, root=None):
    data = unseal(decode(gzip.decompress((directory/"samples.json.gz").read_bytes())))
    require(set(data) == {"build", "samples", "environment", "machine_sha256"}
            and series.sha256(data["machine_sha256"]), "invalid graph metadata")
    check_build(unseal(data["build"]))
    series.check_machine(data["environment"])
    if root is not None:
        require(data["build"] == identity(root), "wrong release")
    machine = directory/"machine.gz"
    if root is not None or machine.exists():
        require(file_hash(machine) == data["machine_sha256"], "wrong machine record")
        before, after = runner.read(machine)
        require(encode(series.machine_summary(before, after)) == encode(data["environment"]), "wrong environment")
    require(report(data["samples"]) == (directory/"comparisons.csv").read_bytes(), "different graph summary")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(required=True, dest="operation")
    build = commands.add_parser("build")
    build.add_argument("directory", type=Path)
    for name in ("collect", "verify"):
        command = commands.add_parser(name)
        command.add_argument("directory", type=Path)
        command.add_argument("--release", type=Path, required=name == "collect")
        if name == "collect":
            command.add_argument("--inputs", type=Path, required=True)
    args = cli.parse_args()
    if args.operation == "build":
        compile_graph(args.directory.resolve())
        return
    if args.operation == "collect":
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            collect(args.release.resolve(), args.directory, args.inputs)
    verify(args.directory, args.release)


if __name__ == "__main__":
    main()
