"""Compare dynamic read/write indices with separate timing and PMU passes."""
import argparse
import gzip
from itertools import combinations, product
import os
from pathlib import Path
import shutil
import signal
from statistics import median
import subprocess
import tempfile
import time

from bench.stamp import runner
from ..first_read import design, observe, pmu, series, tables
from ..records import decode, encode, file_hash, fixed, integer, require, seal, unseal
from ..runner import environment

HERE = Path(__file__).resolve().parent
SOURCE = HERE/"alias.rs"
LINKER = series.HERE/"link.py"
# Use a private directory and a binary name recognized by the unchanged linker.
BINARY = "bin/ordered/ss_search"
ARMS = ("ordered", "matched-ro", "split-ro", "pair-ro")
DESTINATIONS = (0, 1, 64)
BLOCKS = 12
CALLS = 200_000


def check_build(build):
    link = build["link"]
    outputs = link["outputs"]
    libs = build["libraries"]
    require(build["source"] == file_hash(SOURCE) and build["linker"] == file_hash(LINKER)
            and set(libs) == set(series.EXTERNS) and set(libs.values()) <= set(link["inputs"])
            and all(map(series.sha256, link["inputs"])) and set(outputs) == set(design.LAYOUTS)
            and all(map(series.sha256, outputs.values())) and len(set(outputs.values())) == len(outputs),
            "wrong alias release")


def identity(root):
    build = unseal(decode((root/"build.json").read_bytes()))
    check_build(build)
    require(file_hash(root/"cc") == build["linker"]
            and decode((root/"ss_search.json").read_bytes()) == build["link"], "changed linker or inputs")
    for layout, sha in build["link"]["outputs"].items():
        require(file_hash(root/layout/BINARY) == sha, "wrong alias binary")
    return build


def verify_libraries(libraries, linked):
    """Bind both rlibs to the verified short workload in every updates layout."""
    require(set(libraries) == set(series.EXTERNS) and len(set(libraries.values())) == 2,
            "wrong alias libraries")
    for name, sha in libraries.items():
        lib, = (linked/"build/release/deps").glob(f"lib{name}-*.rlib")
        require(file_hash(lib) == sha, f"changed {name} library")
    link = decode((linked/"ss_search.json").read_bytes())
    outputs = link["outputs"]
    require(set(libraries.values()) <= set(link["inputs"]) and all(map(series.sha256, link["inputs"]))
            and set(outputs) == set(design.LAYOUTS) and len(set(outputs.values())) == len(outputs),
            "wrong updates link inputs or layouts")
    features = (linked/"features.txt").read_text()
    require('stm-backends feature "version64"' in features
            and all(f'stm-backends feature "{x}"' not in features for x in ("version32", "test-hooks")),
            "wrong updates features")
    links = {name: file_hash(linked/name) for name in ("ss_search.json", "features.txt", "cc")}
    require(links["cc"] == file_hash(LINKER), "wrong updates linker")
    snapshots = {}
    for layout in design.LAYOUTS:
        record = decode((linked/layout/"verified.json").read_bytes())
        info = unseal(record)
        snapshots[layout] = record["checksum"]
        require(info["study"] == "updates" and info["layout"] == layout and set(info["smoke"]) == set(ARMS)
                and all(info["meta"]["links"][k] == sha for k, sha in links.items()),
                "wrong updates study, layout, trials or metadata")
        build = info["build"].copy()
        observe._ordered(build)
        require(build["version_groups"] is True and build.pop("short_sha256") == outputs[layout]
                == file_hash(linked/layout/BINARY), "wrong updates short binary or version groups")
        build.pop("binary_sha256")
        if layout == design.LAYOUTS[0]:
            common = build
        require(build == common, "different updates builds across layouts")
    return snapshots


def compile_alias(root, linked):
    deps = linked/"build/release/deps"
    libs = {}
    cmd = ["rustc", "+stable", "--edition=2024", "-O", "-D", "warnings", "-L", f"dependency={deps}", SOURCE]
    for name in series.EXTERNS:
        lib, = deps.glob(f"lib{name}-*.rlib")
        libs[name] = file_hash(lib)
        cmd += ["--extern", f"{name}={lib}"]
    before = verify_libraries(libs, linked)
    root.mkdir(parents=True)
    shutil.copyfile(LINKER, root/"cc")
    (root/"cc").chmod(0o755)
    source = file_hash(SOURCE)
    subprocess.run([*cmd, "--test", "-o", root/"test_alias"], check=True)
    subprocess.run([root/"test_alias"], check=True)
    require(verify_libraries(libs, linked) == before, "updates release changed during tests")
    subprocess.run([*cmd, "-C", f"linker={root/'cc'}", "-o", root/"ss_search"], check=True)
    require(verify_libraries(libs, linked) == before, "updates release changed during linking")
    link = decode((root/"ss_search.json").read_bytes())
    build = dict(libraries=libs, source=source, linker=file_hash(LINKER), link=link)
    (root/"build.json").write_text(encode(seal(build))+"\n")
    require(identity(root) == build and file_hash(root/"ss_search") == link["outputs"]["normal"],
            "alias build changed")


def jobs():
    # Each pair runs in both directions within every four consecutive blocks.
    for b in range(BLOCKS):
        for i, j in product(range(3), repeat=2):
            w, k = (b+i) % 3, (b+j) % 3
            order = [ARMS[(b+w+k+t) % 4] for t in (0, 1, 3, 2)]
            passes = ("time", "pmu") if (b+w+k) % 2 else ("pmu", "time")
            for mode, arm in product(passes, order):
                yield dict(block=b+1, layout=design.LAYOUTS[k], src=0, dst=DESTINATIONS[w], mode=mode, arm=arm)


def run(binary, job):
    cmd = ["taskset", "-c", str(series.WORKER), binary, job["arm"], str(job["src"]), str(job["dst"])]
    if job["mode"] == "time":
        child = subprocess.run(cmd, pass_fds=runner.PASS_FDS, timeout=10, capture_output=True, check=True)
        return dict(data=decode(child.stdout), error=child.stderr.decode(), perf="")
    with tempfile.TemporaryDirectory() as directory:
        ctl, ack, output = (Path(directory)/name for name in ("ctl", "ack", "stat"))
        os.mkfifo(ctl, 0o600)
        os.mkfifo(ack, 0o600)
        events = "{" + ",".join(name + ":u" for name in pmu.EVENTS) + "}:D"
        perf = ["perf", "stat", "-D", "-1", f"--control=fifo:{ctl},{ack}",
                "--no-scale", "-x", ";", "-e", events, "-o", output, "--", *cmd, directory]
        with subprocess.Popen(perf, env=dict(os.environ, LC_ALL="C"), pass_fds=runner.PASS_FDS,
                              start_new_session=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
            try:
                stdout, stderr = child.communicate(timeout=10)
            except BaseException:
                # A child blocked on the acknowledgement can outlive perf.
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                raise
        require(child.returncode == 0, f"perf failed: {stderr[:512]}")
        return dict(data=decode(stdout), error=stderr.decode(), perf=output.read_text())


def check(job, raw, duration):
    dst = job["dst"]
    values = [0]*65
    values[dst] = CALLS if dst == 0 else 1
    ns = raw["data"]["elapsed_ns"]
    expected = dict(arm=job["arm"], src=0, dst=dst, attempts=CALLS, commits=CALLS, conflicts=0,
                    sum=CALLS*(CALLS+1)//2 if dst == 0 else CALLS, values=values, elapsed_ns=ns)
    require(encode(raw["data"]) == encode(expected) and integer(ns), "wrong alias update")
    if job["mode"] == "time":
        require(0 < ns <= duration and raw["error"] == raw["perf"] == "", "invalid timing")
        return dict(rate=CALLS*1e9/ns)
    require(ns == 0 and raw["error"] == pmu.BARRIERS, "wrong perf barriers")
    counts, runtime = pmu._counts(raw["perf"])
    require(runtime <= duration, "invalid PMU duration")
    return {name: count/CALLS for name, count in counts.items()}


def report(samples):
    table, previous = {}, 0
    for sample, job in zip(samples, jobs(), strict=True):
        start, end = sample["start"], sample["end"]
        require(encode(sample["job"]) == encode(job) and integer(start) and integer(end)
                and previous <= start < end < 2**64, "wrong sample order")
        previous = end
        key = job["layout"], job["dst"], job["block"], job["arm"]
        table.setdefault(key, {}).update(check(job, sample["raw"], end-start))
    rows = []
    for layout, dst, (left, right), metric in product(
            design.LAYOUTS, DESTINATIONS, combinations(ARMS, 2), ("rate", *pmu.EVENTS)):
        a, z = ([table[layout, dst, b+1, arm][metric] for b in range(BLOCKS)] for arm in (left, right))
        deltas = [y-x for x, y in zip(a, z)]
        row = dict(layout=layout, src=0, dst=dst, left=left, right=right, metric=metric, n=BLOCKS,
                   left_median=median(a), right_median=median(z),
                   wins=sum(d > 0 if metric == "rate" else d < 0 for d in deltas))
        tables._estimate(row, "delta", deltas)
        if all(a):
            tables._estimate(row, "ratio", [y/x for x, y in zip(a, z)])
        else:
            row.update(ratio=None, ratio_low=None, ratio_high=None)
        rows.append(row)
    return tables.csv_bytes(rows)


def collect(root, output):
    require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
    build = identity(root)
    output.mkdir(parents=True)
    before = environment()
    fixed(before)
    samples = []
    for job in jobs():
        layout = job["layout"]
        binary = root/layout/BINARY
        require(file_hash(binary) == build["link"]["outputs"][layout], "changed alias binary")
        start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        raw = run(binary, job)
        end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        check(job, raw, end-start)
        samples.append(dict(job=job, raw=raw, start=start, end=end))
    after = environment()
    summary = series.machine_summary(before, after)
    series.check_machine(summary)
    require(build == identity(root), "release changed")
    runner.seal(output/"machine.gz", [before, after])
    data = runner.packed(seal(dict(build=build, samples=samples, environment=summary,
                                   machine_sha256=file_hash(output/"machine.gz"))))
    runner.publish(output/"samples.json.gz", gzip.compress(data, mtime=0))
    runner.publish(output/"comparisons.csv", report(samples))


def verify(output, root=None):
    data = unseal(decode(gzip.decompress((output/"samples.json.gz").read_bytes())))
    check_build(data["build"])
    series.check_machine(data["environment"])
    require(series.sha256(data["machine_sha256"]), "wrong machine digest")
    if root is not None:
        require(data["build"] == identity(root), "wrong release")
    machine = output/"machine.gz"
    if root is not None or machine.exists():
        require(file_hash(machine) == data["machine_sha256"], "wrong machine snapshots")
        require(series.machine_summary(*runner.read(machine)) == data["environment"], "wrong environment")
    require(report(data["samples"]) == (output/"comparisons.csv").read_bytes(), "wrong alias summary")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(required=True, dest="operation")
    for action in ("build", "collect", "check"):
        cmd = commands.add_parser(action)
        if action != "check":
            cmd.add_argument("root", type=Path)
        cmd.add_argument("linked" if action == "build" else "output", type=Path)
        if action == "check":
            cmd.add_argument("root", type=Path, nargs="?")
    args = cli.parse_args()
    if args.operation == "build":
        compile_alias(args.root.resolve(), args.linked.resolve())
        return
    if args.operation == "collect":
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            collect(args.root.resolve(), args.output)
    verify(args.output, args.root)


if __name__ == "__main__":
    main()
