"""Straight-line reads and dependent probes with tight and oversized logs."""
import argparse
from collections import defaultdict
from functools import lru_cache
import gzip
from itertools import combinations, product
import os
from pathlib import Path
import re
import subprocess
import time

from bench import hx90
from bench.stamp import runner
from ..records import decode, digest, encode, file_hash, fixed, integer, require, seal, unseal
from ..runner import environment
from . import dependent, design, release, tables


HERE = Path(__file__).resolve().parent
WORKER = 6
EXTERNS = ("stm", "stm_backends")
BUILD = "read_series.build.json"
ARMS = design.ARMS["leading"]
SIZES = {2: 200000, 4: 150000, 8: 80000, 16: 40000}
CASES = [(n, r, m) for n, r in [*((n, 16) for n in SIZES), (8, 64)]
         for m in ((n-1, 0, 3) if n == 8 else (n-1, 0))]
ALL_CASES = [*CASES, *dependent.CASES]


def sha256(value):
    return isinstance(value, str) and re.fullmatch("[a-f0-9]{64}", value) is not None


def dependent_hash():
    # The portable tree distributes the changes to probe.rs, not a second source copy.
    source = HERE/"dependent.rs"
    if source.exists():
        return file_hash(source)
    patched = subprocess.check_output(["patch", "-s", "--batch", "--fuzz=0", "-o", "-",
                                       HERE.parent/"reuse/probe.rs", HERE/"dependent.patch"])
    return runner.sha(patched)


def build_inputs(root):
    # Pin the dependency search directory, including transitive rlibs and proc macros.
    deps = root/"build/release/deps"
    return dict(source=file_hash(HERE/"series.rs"), dependent=file_hash(HERE/"dependent.rs"),
                stamp=file_hash(root/"stm-bench.json"),
                linker=file_hash(root/"cc"),
                dependencies={p.name: file_hash(p) for p in deps.iterdir() if p.suffix in (".rlib", ".so")})


def check_build(build):
    require(set(build) == {"source", "dependent", "stamp", "linker", "dependencies", "link"}
            and build["source"] == file_hash(HERE/"series.rs") and build["dependent"] == dependent_hash()
            and sha256(build["stamp"]) and sha256(build["linker"]), "wrong series build or source")
    deps = build["dependencies"]
    require(isinstance(deps, dict) and all(re.fullmatch(r"lib\w+-[a-f0-9]+\.(rlib|so)", k)
            and sha256(v) for k, v in deps.items()), "invalid dependency")
    for name in EXTERNS:
        require(sum(k.startswith(f"lib{name}-") and k.endswith(".rlib") for k in deps) == 1,
                f"missing or ambiguous {name} library")
    link = build["link"]
    require(set(link) == {"inputs", "outputs"} and isinstance(link["inputs"], list)
            and link["inputs"] and all(map(sha256, link["inputs"]))
            and isinstance(link["outputs"], dict) and set(link["outputs"]) == set(design.LAYOUTS)
            and all(map(sha256, link["outputs"].values()))
            and len(set(link["outputs"].values())) == len(design.LAYOUTS), "invalid series link")


def linked_build(root):
    build = dict(build_inputs(root), link=decode((root/"read_series.json").read_bytes()))
    check_build(build)
    for layout, expected in build["link"]["outputs"].items():
        require(file_hash(root/layout/"bin/ordered/read_series") == expected, "wrong series binary")
    return build


def compile_series(root):
    before = build_inputs(root)
    deps = root/"build/release/deps"
    command = ["rustc", "+stable", "--edition=2024", "-O", "-D", "warnings", "-L", f"dependency={deps}"]
    for name in EXTERNS:
        lib, = deps.glob(f"lib{name}-*.rlib")
        command += ["--extern", f"{name}={lib}"]
    source = HERE/"series.rs"
    executable = root/"build/read_series"
    subprocess.run([*command, "--test", source, "-o", root/"build/test_series"], check=True)
    subprocess.run([root/"build/test_series"], check=True)
    require(before == build_inputs(root), "series inputs changed during tests")
    subprocess.run([*command, "-C", f"linker={root/'cc'}", source, "-o", executable], check=True)
    build = linked_build(root)
    require(build == dict(before, link=build["link"]), "series inputs changed during compilation")
    require(file_hash(executable) == build["link"]["outputs"]["normal"], "wrong series release")
    (root/BUILD).write_text(encode(seal(build))+"\n")


@lru_cache(maxsize=None)
def checksum(n, m, requests):
    total = sum((i & m)+1 for i in range(n))
    value = 0
    for _ in range(requests):
        value = (value * 1099511628211 + total) % (1 << 64)
    return value


def check(rows, arm, timed):
    require(arm in ARMS and len(rows) == len(ALL_CASES), "invalid series")
    for row, (n, r, m) in zip(rows[:len(CASES)], CASES, strict=True):
        count = SIZES[n] if timed else 1
        expected = dict(trial=arm, mode="time" if timed else "diag", n=n, read_cap=r, write_cap=8, mask=m,
                        requests=count, successes=count, attempts=count, conflicts=0,
                        checksum=checksum(n, m, count), final_values=list(range(1, 17)))
        if timed:
            require(integer(row["elapsed_ns"]) and row["elapsed_ns"] > 0, "invalid duration")
            expected.update(elapsed_ns=row["elapsed_ns"])
        else:
            distinct = m+1
            hits = n-distinct
            rereads = 0 if arm == "ordered" else hits
            extra = distinct*(hits-rereads)
            expected.update(slot_first=distinct, slot_hits=hits, rereads=rereads, link_entries=0,
                            revalidate_entries=distinct*(distinct-1)//2+extra, cas_attempts=0, prefetched=0)
        require(encode(expected) == encode(row), f"wrong series row {row}")
    dependent.check(rows[len(CASES):], arm, timed)


def jobs():
    for layout, arm in product(design.LAYOUTS, ARMS):
        yield dict(layout=layout, arm=arm, mode="diag", block=0)
    for b in range(12):
        for j in range(3):
            i = (b+j) % len(design.LAYOUTS)
            for arm in design.arms_order("leading", b, i):
                yield dict(layout=design.LAYOUTS[i], arm=arm, mode="time", block=b+1)


def report(samples):
    times = defaultdict(dict)
    previous = 0
    for job, result in zip(jobs(), samples, strict=True):
        require(encode(result["job"]) == encode(job), "out-of-order result")
        start, end = result["start"], result["end"]
        require(integer(start) and integer(end) and previous <= start < end, "overlap")
        previous = end
        rows = result["rows"]
        check(rows, job["arm"], job["mode"] == "time")
        if job["mode"] == "diag":
            continue
        require(sum(x["elapsed_ns"] for x in rows) <= end-start, "elapsed times outside process")
        for row, case in zip(rows, ALL_CASES, strict=True):
            key = job["layout"], case, job["arm"]
            times[key][job["block"]] = row["elapsed_ns"]
    results = []
    for layout, case, (left, right) in product(design.LAYOUTS, ALL_CASES, combinations(ARMS, 2)):
        a, b = (times[layout, case, arm] for arm in (left, right))
        if case in CASES:
            n, r, m = case
            columns = dict(case="straight", reads=n, read_cap=r, write_cap=8, mask=m, period=m+1)
        else:
            columns = dependent.columns(case)
        row = dict(layout=layout, **columns, left=left, right=right, n=len(a))
        ratios = [a[i]/b[i] for i in range(1, 13)]
        tables._estimate(row, "speed", ratios)
        row["speed_wins"] = sum(x > 1 for x in ratios)
        results.append(row)
    return tables.csv_bytes(results)


def identity(root):
    record = decode((root/BUILD).read_bytes())
    require(unseal(record) == linked_build(root), "series build changed")
    for layout in design.LAYOUTS:
        release.checked(root/layout, "leading")
    return record


def machine_summary(before, after):
    settings = fixed(before)
    require(encode(settings) == encode(fixed(after)), "environment drift")
    policy = settings["policies"][str(WORKER)]
    return dict(product=settings["product"], kernel=settings["kernel"],
                fixed_sha256=digest(settings), boot_sha256=digest(settings["boot"]),
                clocksource=settings["clocksource"], controller=settings["affinity"],
                worker=WORKER, isolated=settings["isolated"], smt=settings["smt_active"],
                policy={key: policy[key] for key in hx90.TARGET})


def check_machine(summary):
    kernel = summary.get("kernel")
    require(isinstance(kernel, str) and kernel and "/" not in kernel and sha256(summary.get("boot_sha256"))
            and sha256(summary.get("fixed_sha256")), "invalid series environment identity")
    expected = dict(product="HX90", kernel=kernel, boot_sha256=summary["boot_sha256"],
                    fixed_sha256=summary["fixed_sha256"], clocksource="hpet", controller=[0],
                    worker=WORKER, isolated=hx90.WORKERS, smt="0", policy=hx90.TARGET)
    require(encode(expected) == encode(summary), "invalid series environment")


def collect(root, output):
    require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
    output.mkdir(parents=True)
    build = identity(root)
    before = environment()
    fixed(before)
    samples = []
    for job in jobs():
        arm, mode, layout = job["arm"], job["mode"], job["layout"]
        exe = root/layout/"bin/ordered/read_series"
        require(file_hash(exe) == build["link"]["outputs"][layout], "series binary changed")
        start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        child = subprocess.run(["taskset", "-c", str(WORKER), exe, mode, arm], capture_output=True, timeout=60,
                               check=True, pass_fds=runner.PASS_FDS)
        end = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
        require(not child.stderr, f"unexpected stderr {child.stderr[:200]}")
        rows = [decode(x) for x in child.stdout.splitlines()]
        check(rows, arm, mode == "time")
        samples.append(dict(job=job, start=start, end=end, rows=rows))
    after = environment()
    summary = machine_summary(before, after)
    check_machine(summary)
    require(build == identity(root), "release changed")
    runner.seal(output/"machine.gz", [before, after])
    data = runner.packed(seal(dict(build=build, samples=samples, environment=summary,
                                   machine_sha256=file_hash(output/"machine.gz"))))
    runner.publish(output/"samples.json.gz", gzip.compress(data, mtime=0))
    runner.publish(output/"comparisons.csv", report(samples))


def verify(directory, root=None):
    """Replay portable records. A release also requires the original binaries and raw snapshots."""
    data = unseal(decode(gzip.decompress((directory/"samples.json.gz").read_bytes())))
    require(set(data) == {"build", "samples", "environment", "machine_sha256"}
            and sha256(data["machine_sha256"]), "invalid series metadata")
    check_build(unseal(data["build"]))
    check_machine(data["environment"])
    if root is not None:
        require(data["build"] == identity(root), "wrong release")
    machine = directory/"machine.gz"
    if root is not None or machine.exists():
        require(file_hash(machine) == data["machine_sha256"], "wrong machine record")
        before, after = runner.read(machine)
        require(machine_summary(before, after) == data["environment"], "wrong environment summary")
    require(report(data["samples"]) == (directory/"comparisons.csv").read_bytes(), "different series summary")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("operation", choices=("build", "collect", "verify"))
    cli.add_argument("directory", type=Path)
    cli.add_argument("--release", type=Path)
    args = cli.parse_args()
    if args.operation == "build":
        compile_series(args.directory.resolve())
        return
    if args.operation == "collect":
        require(args.release is not None, "missing release")
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            collect(args.release.resolve(), args.directory)
    verify(args.directory, args.release)


if __name__ == "__main__":
    main()
