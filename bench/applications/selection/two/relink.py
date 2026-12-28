"""Repeat both early-policy probes under five linker section orders."""
import argparse
from collections import defaultdict
from datetime import datetime
import os
from pathlib import Path
from statistics import median
import subprocess
from uuid import uuid4

from bench.applications.records import decode, digest, file_hash, require, seal, unseal
from bench.applications.runner import save
from bench.stamp import runner
if __package__:
    from . import early, pick
else:
    import early
    import pick


SEEDS = (1, 2, 3, 4, 5)
JOBS = tuple((seed, suite) for seed in SEEDS for suite in ("pick", "sensitivity"))


def drivers(base):
    return {"pick": early.driver("pick"), "sensitivity": early.driver("sensitivity").driver(base)}


def command(original, seed, output):
    require(seed in SEEDS and original[-2] == "-o", "invalid linker settings")
    return [*original[:-3], "-C", f"link-arg=-Wl,--shuffle-sections=.text.*={seed}",
            *original[-3:-1], str(output)]


def folder(root, seed, suite):
    return root/f"{seed}-{suite}"


def manifest(parents, root, build=False):
    probes = drivers(parents["pick"])
    bindings = {name: probe.preflight(parents[name]) for name, probe in probes.items()}
    # Use reconstructed commands, never execute command lines from the saved preflight.
    originals = {(name, side): probe.release(parents[name], side, False)
                 for name, probe in probes.items() for side in pick.SIDES}
    seen = {record["binary"] for record in originals.values()}
    programs = {}
    for seed, suite in JOBS:
        directory = folder(root, seed, suite)
        if build:
            directory.mkdir()
        for side in pick.SIDES:
            exe, smoke = directory/side, directory/f"{side}.jsonl"
            original = originals[suite, side]
            cmd = command(original["rustc"], seed, exe)
            if build:
                subprocess.run(cmd, check=True, timeout=180, pass_fds=runner.PASS_FDS)
                with smoke.open("xb") as out:
                    subprocess.run([exe, "diag"], stdout=out, check=True, timeout=30, pass_fds=runner.PASS_FDS)
            sha = file_hash(exe)
            require(sha not in seen and file_hash(smoke) == original["smoke"],
                    f"duplicate layout or changed diagnostic: {exe}")
            seen.add(sha)
            programs[str(exe.relative_to(root))] = dict(command=cmd, binary=sha, diagnostic=original["smoke"])
    if build:
        require(bindings == {name: p.preflight(parents[name]) for name, p in probes.items()},
                "parent changed during build")
    return dict(driver=file_hash(__file__), parents=bindings, programs=programs)


def check_tree(root, measured):
    def entries(path, names):
        paths = list(path.iterdir())
        require(not path.is_symlink() and {p.name for p in paths} == names
                and not any(p.is_symlink() for p in paths), f"unexpected layout files in {path}")
    names = {folder(root, *job).name for job in JOBS} | {"build.json"}
    entries(root, names | ({"complete.json"} if measured else set()))
    for job in JOBS:
        entries(folder(root, *job), {*pick.SIDES, *(s+".jsonl" for s in pick.SIDES)}
                | ({"6"} if measured else set()))


def ranges(rows):
    groups = defaultdict(list)
    for row in rows:
        groups[row["suite"], row["case"]].append(row)
    for (suite, case), group in groups.items():
        require(tuple(r["seed"] for r in group) == SEEDS, "missing or reordered layout")
        speeds = [r["speed"] for r in group]
        yield dict(suite=suite, case=case, layouts=len(group), pairs_each=6,
                   speed_min=min(speeds), speed_median=median(speeds), speed_max=max(speeds))


def measure(parents, root, collect):
    check_tree(root, not collect)
    path = root/"build.json"
    saved = unseal(decode(path.read_bytes()))
    binding = file_hash(path)
    require(saved["manifest"] == manifest(parents, root), "changed layout release")
    probes = drivers(parents["pick"])
    settings = previous = end = None
    tables = defaultdict(list)
    for seed, suite in JOBS:
        directory = folder(root, seed, suite)
        probe = probes[suite]
        # Recheck the two executables around each timed block. Bind the
        # preceding receipt so a block cannot be moved to another position.
        def preflight(current):
            return digest(dict(build=file_hash(path), block=current.name, previous=previous,
                               binaries={s: file_hash(current/s) for s in pick.SIDES}))

        probe.preflight = preflight
        data = probe.block(directory, 6, preflight(directory), collect)
        env = directory/"6/environment.json"
        current = pick.controls.snapshot(env)
        window = unseal(decode(env.read_bytes()))
        start, finish = (datetime.fromisoformat(window[k]["utc"]) for k in ("before", "after"))
        require(end is None or (end <= start and settings == current), "changed settings or block order")
        settings, end = current, finish
        previous = file_hash(directory/"6/complete.gz")
        label = dict(seed=seed, suite=suite)
        hashes = {}
        for side in pick.SIDES:
            hashes[side] = file_hash(directory/side)
            original = saved["manifest"]["programs"][f"{directory.name}/{side}"]
            require(hashes[side] == original["binary"] and
                    file_hash(directory/f"6/diag-{side}.jsonl") == original["diagnostic"],
                    "changed executable or diagnostic")
        tables["hashes"].append(dict(**label, build=binding, receipt=previous, **hashes,
                                     start=start.isoformat(), end=end.isoformat()))
        block = defaultdict(list)
        probe.summary(data, 6, block)
        for name, rows in block.items():
            tables[name].extend(dict(**label, **row) for row in rows)
    tables["ranges"] = list(ranges(tables["medians"]))
    complete = root/"complete.json"
    require(file_hash(path) == binding and saved["manifest"] == manifest(parents, root),
            "layout inputs changed")
    if collect:
        save(complete, seal(dict(blocks=tables["hashes"])))
    check_tree(root, True)
    require(unseal(decode(complete.read_bytes())) == dict(blocks=tables["hashes"]), "changed layout receipts")
    return tables


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("pick", "sensitivity", "root"):
        parser.add_argument(name, type=Path)
    parser.add_argument("stage", choices=("build", "collect", "export"))
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    require(bool(args.out) == (args.stage == "export"), "only export takes --out")
    require(Path(runner.__file__).resolve() == Path.cwd()/"bench/stamp/runner.py", "use isolated PYTHONPATH")
    for path in (args.pick, args.sensitivity, args.root):
        require(not any(p.is_symlink() for p in (path, *path.parents)), "linked run")
    parents = {"pick": args.pick.resolve(), "sensitivity": args.sensitivity.resolve()}
    root = args.root.resolve()
    require(all(not root.is_relative_to(p) and not p.is_relative_to(root) for p in parents.values()),
            "use a separate layout run")
    runner.MEASUREMENT_LOCK = pick.LIVE/"results/applications/.measurement.lock"
    with runner.measurement_lock():
        if not args.out:
            require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
        if args.stage == "build":
            root.mkdir(parents=True)
            save(root/"build.json", seal(dict(run=uuid4().hex, manifest=manifest(parents, root, True))))
            return
        tables = measure(parents, root, args.stage == "collect")
        if args.out:
            require(not any(args.out.resolve().is_relative_to(p) for p in (*parents.values(), root)),
                    "export outside the runs")
            args.out.mkdir(parents=True)
            for name, rows in tables.items():
                pick.write(args.out/(name+".csv"), rows)


if __name__ == "__main__":
    main()
