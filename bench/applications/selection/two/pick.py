"""Direct 2b vs per-attempt choice, from the patched tree on PYTHONPATH."""
import argparse
from collections import defaultdict
from datetime import datetime
from importlib.util import module_from_spec, spec_from_file_location
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
from uuid import uuid4

from bench.applications.optimization.control import write
from bench.applications.records import decode, digest, encode, file_hash, require, seal, unseal
from bench.applications.reread import controls
from bench.applications.runner import save
from bench.stamp import runner

HERE = Path(__file__).resolve().parent
LIVE = HERE.parents[3]
COMBO = HERE.parents[1]/"combination"
SIDES = ("ordered", "pick")


def load(path):
    spec = spec_from_file_location(path.stem, path)
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


updates = load(COMBO/"updates.py")
CASES = (*updates.CASES, "mixed")


def source():
    prepare = load(COMBO/"prepare.py")
    inputs = load(HERE.parent/"prepare.py").inputs
    with tempfile.TemporaryDirectory() as tmp:
        ref = Path(tmp)/"reference"
        prepare.materialize(ref)
        subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"], cwd=ref,
                       input=(HERE/"pick.patch").read_bytes(), check=True)
        files = {str(p): file_hash(ref/p) for p in inputs(ref)}
        require(files == {str(p): file_hash(p) for p in inputs(Path.cwd())},
                "unexpected isolated source")
    return digest(files)


def render():
    prefix, _ = (COMBO/"writes.rs").read_text().split("fn check(", 1)
    return prefix + (HERE/"pick.rs").read_text()


def expected(case, side, diagnostic):
    require(side in SIDES and case in CASES, "invalid probe")
    pick = side == "pick"
    row = updates.expected(case if case != "mixed" else "ascending", "ordered", diagnostic)
    row.update(pick=pick, case=case)
    if case == "mixed":
        n = 4 if diagnostic else row["requests"]
        # Every key contributes twice its series of pre-increment values,
        # except that the duplicate's first pass uses the old value twice.
        visits = [3*n//2]*32 + [n//2]*32
        row.update(requests=n, checksum=sum(v*(2*(k+1)+v-1) for k, v in enumerate(visits)) - 32*n//2)
    if diagnostic and case in ("duplicate", "mixed"):
        d = updates.model("duplicate", "compact" if pick else "ordered")
        row.update(d if case == "duplicate" else {k: 2*(v+row[k]) for k, v in d.items()})
    return row


def read(path, side, diagnostic):
    rows = [decode(line) for line in path.read_bytes().splitlines()]
    for row, case in zip(rows, CASES, strict=True):
        ref = expected(case, side, diagnostic)
        if not diagnostic:
            ns = row.get("elapsed_ns")
            require(type(ns) is int and ns > 0, "invalid timing")
            ref["elapsed_ns"] = ns
        require(encode(row) == encode(ref), f"unexpected {side} trace {row} vs {ref}")
    return rows


def release(root, side, build):
    target = Path("target/pick")/root.name/side
    cargo = ["cargo", "+stable", "build", "--release", "--locked", "-p", "stm", "-p", "stm-backends",
             "--target-dir", str(target), "--no-default-features", "--features",
             f"stm/macros,stm/explicit-layout,stm-backends/version64,stm-backends/ss-{side}"]
    if build:
        subprocess.run(cargo, check=True, timeout=300, pass_fds=runner.PASS_FDS)
    deps = target/"release/deps"
    libs = {}
    flags = []
    for name in ("stm", "stm_backends"):
        [lib] = deps.glob(f"lib{name}-*.rlib")
        libs[str(lib)] = file_hash(lib)
        flags += ["--extern", f"{name}={lib}"]
    exe = root/side
    rustc = ["rustc", "+stable", "--edition", "2024", "-D", "warnings", "-C", "panic=abort",
             "-O", "-L", f"dependency={deps}", *flags, str(root/"pick.rs"), "-o", str(exe)]
    smoke = root/f"{side}.jsonl"
    if build:
        subprocess.run(rustc, check=True, timeout=180, pass_fds=runner.PASS_FDS)
        with smoke.open("xb") as out:
            subprocess.run([exe, "diag"], stdout=out, check=True, timeout=30, pass_fds=runner.PASS_FDS)
    read(smoke, side, True)
    return dict(cargo=cargo, rustc=rustc, libs=libs, binary=file_hash(exe), smoke=file_hash(smoke))


def preflight(root, build=False):
    path = root/"preflight.json"
    probe = root/"pick.rs"
    if build:
        root.mkdir(parents=True)
        probe.write_text(render())
        before = source()
    require(probe.read_bytes() == render().encode(), "changed probe source")
    releases = {v: release(root, v, build) for v in SIDES}
    record = dict(source=source(), releases=releases, generated=file_hash(probe),
                  model=file_hash(updates.__file__), driver=file_hash(__file__), patch=file_hash(HERE/"pick.patch"))
    if build:
        require(before == record["source"], "source changed during build")
        save(path, seal(dict(record, run=uuid4().hex)))
    saved = unseal(decode(path.read_bytes()))
    saved.pop("run")
    require(record == saved, "changed release or script")
    return file_hash(path)


def order(n):
    require(n in (6, 12), "unexpected pair count")
    for rep in range(n+1):
        for side in SIDES[::-1] if rep and rep % 2 == 0 else SIDES:
            yield rep, side, f"{rep or 'diag'}-{side}.jsonl"


def block(root, n, binding, collect=False):
    directory = root/str(n)
    env = directory/"environment.json"
    previous = root/"6/complete.gz"
    prior = file_hash(previous) if n == 12 else None
    settings = controls.snapshot(previous.parent/"environment.json") if prior else None
    if collect:
        directory.mkdir()
        with controls.window(env, settings):
            for rep, side, name in order(n):
                args = ["taskset", "-c", "2", root/side, *([] if rep else ["diag"])]
                with (directory/name).open("xb") as out:
                    subprocess.run(args, check=True, timeout=120, stdout=out, pass_fds=runner.PASS_FDS)
                read(directory/name, side, not rep)
        require(binding == preflight(root), "changed preflight")
    current = controls.snapshot(env)
    record = unseal(decode(env.read_bytes()))
    start, end = (datetime.fromisoformat(record[k]["utc"]) for k in ("before", "after"))
    require(start.tzinfo and end.tzinfo and start < end, "invalid measurement window")
    if prior:
        initial = unseal(decode((previous.parent/"environment.json").read_bytes()))
        require(datetime.fromisoformat(initial["after"]["utc"]) <= start, "overlapping or reversed blocks")
    require(settings is None or settings == current, "different settings")
    names = [name for _, _, name in order(n)] + ["environment.before.json", "environment.json"]
    receipt = dict(pairs=n, preflight=binding, previous=prior,
                   files=[[name, file_hash(directory/name)] for name in names])
    path = directory/"complete.gz"
    if collect:
        runner.seal(path, receipt)
    require(not directory.is_symlink() and {p.name for p in directory.iterdir()} == {*names, path.name}
            and all(not p.is_symlink() for p in directory.iterdir()) and runner.read(path) == receipt,
            "unexpected or changed measurement")
    return {(rep, side): read(directory/name, side, not rep) for rep, side, name in order(n)}


def summary(data, n, tables):
    for i, case in enumerate(CASES):
        label = dict(left="ordered", right="pick", case=case, pairs=n)
        for side in SIDES:
            tables["diagnostics"].append(dict(pairs=n, variant=side, **data[0, side][i]))
        rows = []
        for rep in range(1, n+1):
            a, b = (data[rep, side][i] for side in SIDES)
            count = a["requests"]
            rows.append(dict(**label, pair=rep, first="left" if rep % 2 else "right", requests=count,
                             checksum=a["checksum"], left_ns=a["elapsed_ns"]/count,
                             right_ns=b["elapsed_ns"]/count, speed=a["elapsed_ns"]/b["elapsed_ns"]))
        tables["pairs"].extend(rows)
        ratios = sorted(row["speed"] for row in rows)
        stats = {key: median(r[key] for r in rows) for key in ("left_ns", "right_ns", "speed")}
        tables["medians"].append(dict(**label, **stats, speed_min=ratios[0], speed_max=ratios[-1],
                                      speed_lo=ratios[2] if n == 12 else "", speed_hi=ratios[-3] if n == 12 else ""))
        print(n, case, f"{stats['speed']:.4f}")


def plan(root, stage, repeat=False):
    files = {"preflight.json", "pick.rs", *SIDES, *(v+".jsonl" for v in SIDES)}
    entries = list(root.iterdir())
    require(not root.is_symlink() and all(not p.is_symlink() for p in entries),
            "linked measurement root or entry")
    blocks = (6, 12) if repeat or (stage == "export" and (root/"12").is_dir()) else (6,)
    existing = blocks if stage == "export" else blocks[:-1]
    require({p.name for p in entries} == files | set(map(str, existing))
            and all((root/name).is_file() for name in files)
            and all((root/str(n)).is_dir() for n in existing), "unexpected measurement root contents")
    return blocks


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("stage", choices=("build", "collect", "export"))
    parser.add_argument("--repeat", action="store_true")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    require(not any(p.is_symlink() for p in (args.root, *args.root.parents)), "linked measurement path")
    root = args.root.resolve()
    require(not args.repeat or args.stage == "collect", "repeat only collect")
    require(bool(args.out) == (args.stage == "export"), "export needs a new --out")
    require(Path(runner.__file__).resolve() == Path.cwd()/"bench/stamp/runner.py", "use isolated PYTHONPATH")
    runner.MEASUREMENT_LOCK = LIVE/"results/applications/.measurement.lock"
    with runner.measurement_lock():
        if not args.out:
            require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
        if args.stage == "build":
            preflight(root, True)
            return
        blocks = plan(root, args.stage, args.repeat)
        binding = preflight(root)
        tables = defaultdict(list)
        for n in blocks:
            collect = args.stage == "collect" and (n == 12) == args.repeat
            summary(block(root, n, binding, collect), n, tables)
            tables["hashes"].append(dict(pairs=n, preflight=binding, receipt=file_hash(root/str(n)/"complete.gz"),
                                          **{v: file_hash(root/v) for v in SIDES}))
        require(plan(root, "export") == blocks, "changed measurement plan")
        if args.out:
            require(not args.out.resolve().is_relative_to(root), "export outside measurement directory")
            args.out.mkdir(parents=True)
            for name, rows in tables.items():
                write(args.out/(name+".csv"), rows)


if __name__ == "__main__":
    main()
