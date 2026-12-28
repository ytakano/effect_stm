"""Repeat the four range comparisons under five independent linker layouts."""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
from statistics import median
import subprocess
from tempfile import TemporaryDirectory

from bench.applications.records import decode, digest, file_hash, require, seal, unseal
from bench.applications.runner import save
from bench.stamp import runner

if __package__:
    from . import range_results as base
else:
    import range_results as base

weak = base.weak
SEEDS = (1, 2, 3, 4, 5)
PAIRS = 6
NAMES = {f"{a}-vs-{b}": (a, b) for a, b in weak.COMPARISONS}


def folder(root, seed):
    return root/"layout"/f"seed-{seed}"


def executable(root, seed, variant):
    return folder(root, seed)/"bin"/variant


def flag(seed):
    return f"link-arg=-Wl,--shuffle-sections=.text.*={seed}"


def identity(root, seed, variant, *, compiling=False):
    original = weak.executable(root, variant)
    path = original.with_suffix(".json")
    record = unseal(decode(path.read_bytes()))
    cmd = record["command"]
    if compiling:
        # Never run a command from a receipt without checking it against local inputs.
        args, hashes = weak.libraries(root, variant)
        expected = ["rustc", "+stable", "--edition", "2024", "-D", "warnings", "-C", "panic=abort",
                    "-O", *args, str(weak.PROBE), "-o", str(original)]
        require(cmd == expected and hashes == record["libraries"], "different original build")
    # Recover the original output location so published runs can be replayed elsewhere.
    output = executable(Path(cmd[-1]).parents[1], seed, variant)
    command = [*cmd[:-3], "-C", flag(seed), *cmd[-3:-1], str(output)]
    return dict(seed=seed, variant=variant, cpu=base.CPUS[variant], command=command,
                original=file_hash(path), probe=file_hash(root/"range-probe.json"))


def link(root, seed, variant, probe):
    exe = executable(root, seed, variant)
    exe.parent.mkdir(parents=True, exist_ok=True)
    info = identity(root, seed, variant, compiling=True)
    require(not exe.exists() and not exe.with_suffix(".json").exists(), "existing layout build")
    run = dict(check=True, timeout=180, pass_fds=runner.PASS_FDS)
    subprocess.run(["taskset", "-c", str(info["cpu"]), *info["command"]], **run)
    sha = file_hash(exe)
    result = subprocess.run([exe, "diag"], stdout=subprocess.PIPE, **run)
    data = [decode(line) for line in result.stdout.splitlines()]
    require(len(data) == 16 and digest(data) == probe["diagnostics"][variant], "changed diagnostics")
    require(sha == file_hash(exe) and info == identity(root, seed, variant, compiling=True),
            "inputs changed while linking")
    save(exe.with_suffix(".json"), seal(dict(**info, executable=sha, diagnostics=data)))


def driver(seed, probe):
    module = weak.driver()
    module.executable = lambda root, variant: executable(root, seed, variant)

    def binding(root, sides):
        original = weak.binding(root, sides)
        builds = {}
        for v in sides:
            exe = module.executable(root, v)
            path = exe.with_suffix(".json")
            record = unseal(decode(path.read_bytes()))
            require(digest(record.pop("diagnostics")) == probe["diagnostics"][v]
                    and record == dict(**identity(root, seed, v), executable=file_hash(exe)),
                    f"changed layout build for {seed}/{v}")
            builds[v] = file_hash(path)
        return dict(seed=seed, original=original, builds=builds, script=file_hash(__file__))

    module.binding = binding
    return module


def manifest(root, probe):
    return {str(s): driver(s, probe).binding(root, weak.VARIANTS) for s in SEEDS}


def build(root):
    probe = base.check_probe(root, archived=True)
    require(base.build.freeze(root) == probe["source"], "wrong build environment")
    (root/"layout").mkdir()
    with ThreadPoolExecutor(max_workers=len(base.CPUS)) as pool:
        for seed in SEEDS:
            jobs = [pool.submit(link, root, seed, v, probe) for v in weak.VARIANTS]
            for job in jobs:
                job.result()
            print("seed", seed, "diagnostics passed", flush=True)
    require(probe == base.check_probe(root, archived=True) and base.build.freeze(root) == probe["source"],
            "source changed during layout build")
    save(root/"layout/builds.json", seal(manifest(root, probe)))


def checked(root, *, archived=False):
    probe = base.check_probe(root, archived=archived)
    saved = unseal(decode((root/"layout/builds.json").read_bytes()))
    require(saved == manifest(root, probe), "changed layout manifest")
    return probe


def collect(root):
    probe = checked(root)
    require(not any((folder(root, s)/"weak").exists() for s in SEEDS), "existing layout comparison")
    for seed in SEEDS:
        module = driver(seed, probe)
        for name, (left, right) in NAMES.items():
            path = folder(root, seed)/"weak"/name
            print(path, PAIRS, "pairs", flush=True)
            module.collect(root, path, left, right, PAIRS)


def summary(rows):
    columns = ("comparison", "left", "right", "case", "n", "stop")
    groups = defaultdict(list)
    for row in rows:
        groups[tuple(row[k] for k in columns)].append((row["seed"], row["speed"]))
    require(len(groups) == 64, "incomplete layout comparisons")
    for key, items in groups.items():
        seeds, speeds = zip(*items)
        require(seeds == SEEDS, "missing or duplicate layout")
        yield dict(zip(columns, key), seeds=len(seeds), speed_min=min(speeds),
                   speed_median=median(speeds), speed_max=max(speeds), all_faster=min(speeds) > 1)


def export(root, out):
    require(not out.exists(), "existing output")
    probe = checked(root, archived=True)
    tables, receipts = defaultdict(list), {}
    for seed in SEEDS:
        module = driver(seed, probe)
        directory = folder(root, seed)/"weak"
        require({p.name for p in directory.iterdir()} == NAMES.keys(), "missing or extra comparisons")
        for name, (left, right) in NAMES.items():
            path = directory/name
            receipt = path/"complete.json"
            receipts[str(receipt.relative_to(root))] = file_hash(receipt)
            meta = unseal(decode(receipt.read_bytes()))
            require((meta["left"], meta["right"], meta["pairs"]) == (left, right, PAIRS),
                    "wrong layout comparison")
            patterns = module.verify(root, path)
            labels = dict(seed=seed, comparison=name, left=left, right=right)
            for table, rows in (("patterns", patterns), ("pairs", base.rows(path/"pairs.csv")),
                                ("diagnostics", base.rows(path/"diagnostics.csv"))):
                tables[table].extend(labels | row for row in rows)
        for v in weak.VARIANTS:
            exe = module.executable(root, v)
            libs = probe["libraries"][v]
            tables["builds"].append(dict(seed=seed, variant=v, cpu=base.CPUS[v], shuffle=flag(seed),
                features=base.command(root, v)[-1], stm_sha256=libs["stm"], backend_sha256=libs["stm_backends"],
                original_sha256=probe["binding"]["builds"][v], build_sha256=file_hash(exe.with_suffix(".json")),
                sha256=file_hash(exe)))
    tables["summary"] = list(summary(tables["patterns"]))
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp)/"tables"
        for name, data in tables.items():
            base.control.write(stage/(name+".csv"), data)
        require(probe == checked(root, archived=True) and all(file_hash(root/p) == h for p, h in receipts.items()),
                "changed layout evidence")
        scripts = ("layout.py", "layout.md", "range_results.py", "weak.py", "weak.rs",
                   "patterns.py", "challenge.py", "prepare.py", "range.md")
        meta = dict(run=root.name, seeds=SEEDS, pairs=PAIRS, source=probe["source"], patches=probe["patches"],
                    base_revision=base.prepare.REV, archive=file_hash(root/"source.tar.gz"),
                    probe=file_hash(root/"range-probe.json"), manifest=file_hash(root/"layout/builds.json"),
                    receipts=receipts, drivers={p: file_hash(base.HERE/p) for p in scripts},
                    tables={p.name: file_hash(p) for p in stage.glob("*.csv")})
        save(stage/"provenance.json", seal(meta))
        require(not out.exists(), "existing output")
        stage.rename(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    subs = parser.add_subparsers(dest="command", required=True)
    subs.add_parser("build")
    subs.add_parser("collect")
    subs.add_parser("export").add_argument("out", type=Path)
    args = parser.parse_args(argv)
    root = args.root.resolve()
    require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
    runner.MEASUREMENT_LOCK = root.parent/"applications/.measurement.lock"
    with runner.measurement_lock():
        if args.command == "build":
            build(root)
        elif args.command == "collect":
            collect(root)
        else:
            export(root, args.out.resolve())


if __name__ == "__main__":
    main()
