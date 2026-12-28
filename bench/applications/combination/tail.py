"""Test a correction for appends and a counterexample with immediately repeated reads."""
import argparse
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from bench.applications.optimization import control
from bench.applications.records import decode, file_hash, require
from bench.applications.reread import controls
from bench.stamp import runner
import prepare
from screen import TRIPLE
import updates

HERE = prepare.HERE
FEATURES = ("stm/macros,stm/explicit-layout,stm/version-groups,stm-backends/all-backends,"
            "stm-backends/version64,stm-backends/version-groups,stm-backends/ss-compact,"
            "stm-backends/ss-ordered,stm-backends/ss-loop-prefetch")
PATCHES = {"original": None, "advance": "tail.patch", "filter": "filter.patch"}
COMPARISONS = (("aa", "original"), ("advance", "advance"), ("filter", "filter"))
PROBES = ("writes", "tail_reads")
CASES = (*updates.CASES, "adjacent")
FILES = ("experiment.patch", "tail.patch", "filter.patch", "tail.md", "tail.py", "updates.py", "prepare.py",
         *(p+".rs" for p in PROBES))
PAIRS = 12


def build(root):
    root.mkdir(parents=True)
    for name, patch in PATCHES.items():
        with TemporaryDirectory() as tmp:
            source = Path(tmp)/"src"
            prepare.materialize(source)
            if patch:
                subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"],
                               cwd=source, input=(HERE/patch).read_bytes(), check=True)
            subprocess.run(["cargo", "+stable", "build", "--release", "--locked", "-p", "stm",
                            "-p", "stm-backends", "--features", FEATURES], check=True, cwd=source)
            deps = source/"target/release/deps"
            libs = []
            for lib in ("stm", "stm_backends"):
                [path] = deps.glob(f"lib{lib}-*.rlib")
                libs.extend(["--extern", f"{lib}={path}"])
            for probe in PROBES:
                subprocess.run(["rustc", "+stable", "--edition", "2024", "-C", "panic=abort", "-D", "warnings",
                                "-O", "-L", f"dependency={deps}", *libs, str(HERE/(probe+".rs")),
                                "-o", root/f"{name}-{probe}"], check=True, cwd=source)
    runner.seal(root/"build.gz", dict(files=hashes(root), revision=prepare.REV, features=FEATURES,
                rustc=subprocess.check_output(["rustc", "+stable", "-Vv"], text=True)))


def hashes(root):
    return {p.name: file_hash(p) for p in [*(HERE/k for k in FILES),
            *(root/f"{v}-{k}" for v in PATCHES for k in PROBES)]}


def plan():
    for name in PATCHES:
        yield "diagnostic", 0, name
    for control_name, right in COMPARISONS:
        for i in range(PAIRS):
            for side in (("right", "left") if i % 2 else ("left", "right")):
                yield control_name+"-"+side, i+1, right if side == "right" else "original"


def adjacent(variant, diagnostic):
    requests = 1 if diagnostic else 5000
    row = dict(case="adjacent", m=64, requests=requests, checksum=65*66*requests,
               compact=True, ordered=True, position=True, loop_prefetch=True)
    if diagnostic:
        # Three probes of cell zero, a mask collision on cell 64, and a repeat after each append.
        sequential = sum(range(1, 65))
        slots = 3 + 64 + 64 + (sequential if variant == "advance" else 0)
        # A read-only commit has no separate validation pass in this backend.
        row.update(position_hits=1 if variant == "advance" else 65, revalidate=1+sequential, link=0,
                   pending=0, loop_prepared=0, prefetched=0, cas_attempts=0, slot=slots, rereads=66,
                   scanned_entries=slots+1+sequential)
    return row


def checked(values, variant, diagnostic):
    # In the truncated case the first new read sees the end of the log.
    # The remaining 2*(M-1)-1 new reads no longer probe a stale position.
    for row, case in zip(values, CASES, strict=True):
        expected = (adjacent(variant, diagnostic) if case == "adjacent" else
                    updates.expected(case, TRIPLE, diagnostic))
        if diagnostic and case == "break":
            # Only the new indirect keys at offsets 2..M-1 have both a stale
            # prediction and a clear mask bit. Their destinations collide.
            saved = {"original": 0, "advance": 2*(updates.M-1)-1, "filter": updates.M-2}
            for counter in ("slot", "scanned_entries"):
                expected[counter] -= saved[variant]
        if not diagnostic:
            require(type(row["elapsed_ns"]) is int and row["elapsed_ns"] > 0, "bad update timer")
            expected["elapsed_ns"] = row["elapsed_ns"]
        require(row == expected and all(type(row[k]) is type(v) for k, v in expected.items()),
                "incorrect update result or scan count")
    return {r["case"]: r for r in values}


def measure(root):
    require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
    runner.MEASUREMENT_LOCK = HERE.parents[2]/"results/applications/.measurement.lock"
    expected = runner.read(root/"build.gz")["files"]
    with runner.measurement_lock(), controls.window(root/"environment.json"):
        for index, (label, number, variant) in enumerate(plan()):
            diagnostic = label == "diagnostic"
            values = []
            for probe in PROBES:
                binary = root/f"{variant}-{probe}"
                require(file_hash(binary) == expected[binary.name], "changed cursor probe")
                raw = subprocess.check_output(["taskset", "-c", "2", binary, *(["diag"] if diagnostic else [])],
                                              pass_fds=runner.PASS_FDS, timeout=120)
                require(file_hash(binary) == expected[binary.name], "changed cursor probe")
                values.extend(decode(line) for line in raw.splitlines())
            runner.seal(root/f"{index:02}.gz", [label, number, variant, values])
            checked(values, variant, diagnostic)
    require(hashes(root) == expected, "changed cursor experiment")
    runner.seal(root/"complete.gz", receipt(root))


def receipt(root):
    return {p.name: file_hash(p) for p in root.iterdir() if p.name != "complete.gz"}


def replay(root, out):
    controls.snapshot(root/"environment.json")
    require(runner.read(root/"complete.gz") == receipt(root), "incomplete cursor experiment")
    data = {}
    for i, key in enumerate(plan()):
        *meta, values = runner.read(root/f"{i:02}.gz")
        require(tuple(meta) == key, "wrong cursor trial order")
        label, number, variant = key
        group = checked(values, variant, label == "diagnostic")
        data[label, number, variant] = group
    result = []
    for comparison, right in COMPARISONS:
        for case in CASES:
            def count(name):
                return data["diagnostic", 0, name][case]["slot"]
            for i in range(1, PAIRS+1):
                a = data[comparison+"-left", i, "original"][case]
                b = data[comparison+"-right", i, right][case]
                result.append(dict(comparison=comparison, case=case, pair=i, first="left" if i%2 else "right",
                                   left_ns=a["elapsed_ns"]/a["requests"], right_ns=b["elapsed_ns"]/b["requests"],
                                   speed=a["elapsed_ns"]/b["elapsed_ns"],
                                   left_slot=count("original"), right_slot=count(right)))
    require(not out.exists(), "choose a new CSV")
    control.write(out, result)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("action", choices=("build", "run", "replay"))
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    root = args.root.resolve()
    if args.action == "build":
        build(root)
    saved = runner.read(root/"build.gz")
    require(saved["files"] == hashes(root) and saved["revision"] == prepare.REV and saved["features"] == FEATURES,
            "changed cursor experiment")
    if args.action == "run":
        measure(root)
    if args.action == "replay":
        if not args.out:
            parser.error("choose --out CSV")
        replay(root, args.out)
