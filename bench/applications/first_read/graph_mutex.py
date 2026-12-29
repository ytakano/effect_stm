"""Compare one mutex per transaction with ordered and matched on Bayes and Yada traces."""
import argparse
import gzip
from itertools import combinations, permutations, product
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time

from bench.stamp import runner
from ..records import decode, encode, file_hash, fixed, integer, require, seal, unseal
from ..runner import environment
from . import calls, design, graph, series, tables
from .graph import BUILD, CONDITIONS, EXTERNS, ROUNDS


ARMS = ("mutex", "ordered", "matched")
ORDERS = tuple(permutations(ARMS))
BLOCKS = 2 * len(ORDERS)


def source():
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)/"read_graph.rs"
        base.write_bytes(graph.source())
        return subprocess.check_output(["patch", "-s", "--batch", "--fuzz=0", "-o", "-",
                                        base, graph.HERE/"graph_mutex.patch"])


def build_inputs(root):
    inputs = graph.build_inputs(root)
    return dict(inputs, base_source=inputs["source"], source=runner.sha(source()))


def check_build(build):
    # Preserve and check both the unmodified graph source and the actual rustc input.
    require(build["source"] == runner.sha(source()), "wrong mutex replay source")
    base = dict(build)
    base["source"] = base.pop("base_source")
    graph.check_build(base)


def linked(root):
    build = dict(build_inputs(root), link=decode((root/"read_graph.json").read_bytes()))
    check_build(build)
    for layout, expected in build["link"]["outputs"].items():
        calls.verified(root/layout, "isolated")
        require(file_hash(root/layout/"bin/ordered/read_graph") == expected, "wrong graph binary")
    return build


def compile_graph(root):
    test, binary = root/"build/test_graph", root/"build/read_graph"
    paths = [root/BUILD, root/"read_graph.json", test, binary,
             *(root/layout/"bin/ordered/read_graph" for layout in design.LAYOUTS)]
    require(not any(os.path.lexists(path) for path in paths), "graph build already exists")
    for layout in design.LAYOUTS:
        calls.verified(root/layout, "isolated")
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
    subprocess.run([*cmd, "--test", "-", "-o", test], input=code, check=True)
    subprocess.run([test], check=True)
    require(before == build_inputs(root), "graph inputs changed during tests")
    subprocess.run([*cmd, "-C", f"linker={root/'cc'}", "-", "-o", binary], input=code, check=True)
    build = linked(root)
    require(build == dict(before, link=build["link"])
            and file_hash(binary) == build["link"]["outputs"]["normal"], "graph build changed")
    with (root/BUILD).open("x") as stream:
        stream.write(encode(seal(build))+"")


def identity(root):
    record = decode((root/BUILD).read_bytes())
    require(unseal(record) == linked(root), "graph release changed")
    return record


def jobs():
    for block in range(BLOCKS+1):
        for j, k in product(range(len(CONDITIONS)), range(len(design.LAYOUTS))):
            i = (j + block) % len(CONDITIONS)
            layout = (k + block) % len(design.LAYOUTS)
            case, mapping = CONDITIONS[i]
            order = ORDERS[(block - 1 + i + layout) % len(ORDERS)] if block else ARMS
            for arm in order:
                yield dict(case=case, mapping=mapping, layout=design.LAYOUTS[layout], arm=arm,
                           mode="time" if block else "diag", rounds=ROUNDS[case] if block else 1, block=block)


def check(job, row, refs, duration):
    if job["arm"] != "mutex":
        return graph.check(job, row, refs, duration)
    ref = refs[job["case"], job["mapping"], "ordered"]
    expected = dict(trial="mutex", mode=job["mode"], rounds=job["rounds"],
                    input_sha256=ref["input_sha256"], transactions=ref["transactions"], checksum=ref["checksum"])
    if job["mode"] == "diag":
        expected.update(checked=True)
    else:
        elapsed = row.get("elapsed_ns")
        require(integer(elapsed) and 0 < elapsed <= duration, "invalid mutex duration")
        expected.update(elapsed_ns=elapsed)
    require(encode(expected) == encode(row), f"wrong mutex result {job}: {row}")


def report(samples):
    refs, times = graph.references(), {}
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
        row = dict(layout=layout, case=case, mapping=mapping, left=left, right=right, n=BLOCKS)
        a, b = ([times[layout, case, mapping, arm, i] for i in range(1, BLOCKS+1)] for arm in (left, right))
        ratios = [x/y for x, y in zip(a, b, strict=True)]
        tables._estimate(row, "speed", ratios)
        row["speed_wins"] = sum(x > 1 for x in ratios)
        count = ROUNDS[case] * refs[case, mapping, "ordered"]["transactions"]
        require(count > 0, "empty replay")
        row.update(left_ns_per_tx=median(a)/count, right_ns_per_tx=median(b)/count)
        results.append(row)
    return tables.csv_bytes(results)


def collect(root, output, inputs):
    require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
    output.mkdir(parents=True)
    build, refs = identity(root), graph.references()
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
