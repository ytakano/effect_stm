"""Build, diagnose, collect or export the four isolated range comparisons."""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory

from bench.applications.optimization import build, control
from bench.applications.records import decode, digest, file_hash, require, seal, unseal
from bench.applications.reread.screen_results import rows
from bench.applications.runner import save
from bench.stamp import runner

if __package__:
    from . import prepare, weak
else:
    import prepare, weak

HERE = Path(__file__).resolve().parent
CPUS = {"ordered": 8, "adaptive": 10, "range": 12, "adaptive-range": 14}
PHASES = (("initial", "weak", 6), ("recheck", "repeat-weak", 12))
COMMON = ["stm/explicit-layout", "stm/macros", "stm/version-groups", "stm-backends/version-groups"]


def target(root, variant):
    return Path("target")/root.name/variant


def command(root, variant):
    features = COMMON + ["stm-backends/ss-"+part for part in variant.split("-")]
    return ["taskset", "-c", str(CPUS[variant]), "cargo", "+stable", "build", "--locked",
            "--release", "--target-dir", str(target(root, variant)), "-p", "stm", "-p",
            "stm-backends", "--features", ",".join(features)]


def libraries(root, variant):
    """Check the exact Cargo features for prebuilt and fresh releases alike."""
    _, hashes = weak.libraries(root, variant)
    return {Path(p).name[3:].split("-")[0]: h for p, h in hashes.items() if p.endswith(".rlib")}


def archived_libraries(root, variant):
    """Replay a sealed release when the entire Cargo cache was omitted."""
    path = weak.executable(root, variant).with_suffix(".json")
    meta = unseal(decode(path.read_bytes()))
    hashes = meta["libraries"]
    release = target(root, variant)/"release"
    deps, fingerprints = release/"deps", release/".fingerprint"
    require(len(hashes) == 4 and all(re.fullmatch("[0-9a-f]{64}", h) for h in hashes.values()),
            f"invalid library hashes for {variant}")
    result = {}
    for crate in ("stm", "stm_backends"):
        paths = [Path(p) for p in hashes if Path(p).parent == deps
                 and re.fullmatch(f"lib{crate}-[0-9a-f]+[.]rlib", Path(p).name)]
        require(len(paths) == 1, f"invalid library path for {variant}/{crate}")
        lib = paths[0]
        ident = lib.stem[3:].replace("_", "-")
        info = fingerprints/ident/f"lib-{crate}.json"
        require(str(info) in hashes and f"{crate}={lib}" in meta["command"],
                f"inconsistent build record for {variant}/{crate}")
        result[crate] = hashes[str(lib)]
    if deps.exists() or fingerprints.exists():
        require(weak.libraries(root, variant)[1] == hashes, f"changed Cargo artifacts for {variant}")
    return result


def releases(root):
    root.mkdir(parents=True, exist_ok=True)
    require(not (root/"range-probe.json").exists(), "release already probed")
    source = build.freeze(root)
    with ThreadPoolExecutor(max_workers=len(CPUS)) as pool:
        jobs = [pool.submit(subprocess.run, command(root, v), check=True,
                            pass_fds=runner.PASS_FDS) for v in CPUS]
        for job in jobs:
            job.result()
    require(build.freeze(root) == source, "source changed during build")
    for variant in CPUS:
        libraries(root, variant)


def inputs(root, *, archived=False):
    source = unseal(decode((root/"source.json").read_bytes()))
    require(source["archive"] == file_hash(root/"source.tar.gz"), "source archive changed")
    read = archived_libraries if archived else libraries
    return dict(source=file_hash(root/"source.json"),
                libraries={v: read(root, v) for v in CPUS},
                patches={p: file_hash(HERE/p) for p in prepare.PATCHES["range"]})


def probe(root):
    prepare.verify(Path.cwd(), "range")
    before = inputs(root)
    require(build.freeze(root) == before["source"], "wrong release source")
    diagnostics = {}
    for variant in CPUS:
        data = weak.build(root, variant)
        require(len(data) == 16, f"incomplete diagnostics for {variant}")
        diagnostics[variant] = digest(data)
        print(variant, len(data), "diagnostics passed", flush=True)
    require(before == inputs(root) and build.freeze(root) == before["source"], "probe inputs changed")
    record = dict(**before, binding=weak.binding(root, tuple(CPUS)), diagnostics=diagnostics)
    path = root/"range-probe.json"
    if path.exists():
        require(unseal(decode(path.read_bytes())) == record, "changed probe")
    else:
        save(path, seal(record))


def check_probe(root, *, archived=False):
    record = unseal(decode((root/"range-probe.json").read_bytes()))
    require(record["binding"] == weak.binding(root, tuple(CPUS))
            and all(record[k] == v for k, v in inputs(root, archived=archived).items())
            and set(record["diagnostics"]) == CPUS.keys(), "changed release or probe")
    if archived:
        for v in CPUS:
            expected = [weak.expected(case, v, True) for case in weak.CASES]
            require(record["diagnostics"][v] == digest(expected), f"changed diagnostics for {v}")
    return record


def collect(root, repeat):
    check_probe(root)
    _, folder, count = PHASES[int(repeat)]
    base = root/folder
    require(not base.exists(), "measurement already exists")
    for left, right in weak.COMPARISONS:
        directory = base/f"{left}-vs-{right}"
        print(directory, count, "pairs", flush=True)
        weak.collect(root, directory, left, right, pairs=count)


def block(root, directory, phase, count, left, right, tables):
    meta = unseal(decode((directory/"complete.json").read_bytes()))
    require((meta["left"], meta["right"], meta["pairs"]) == (left, right, count),
            f"wrong comparison or phase in {directory}")
    labels = dict(comparison=directory.name, phase=phase, pairs=count, left=left, right=right)
    summary = weak.verify(root, directory)
    pairs = rows(directory/"pairs.csv")
    diagnostics = rows(directory/"diagnostics.csv")
    require((len(summary), len(pairs), len(diagnostics)) == (16, 16*count, 32),
            f"incomplete results in {directory}")
    for row in summary:
        require(all((key in row) == (count == 12) for key in ("speed_lo", "speed_hi")),
                "wrong interval for phase")
        tables["patterns"].append(dict(labels, speed_lo=None, speed_hi=None) | row)
    tables["pairs"].extend(dict(labels, **row) for row in pairs)
    tables["diagnostics"].extend(dict(labels, **row) for row in diagnostics)


def export(root, out):
    require(not out.exists(), "output directory already exists")
    record = check_probe(root, archived=True)
    tables, receipts = defaultdict(list), {}
    names = {f"{a}-vs-{b}": (a, b) for a, b in weak.COMPARISONS}
    require(len(names) == 4, "expected four comparisons")
    for phase, folder, count in PHASES:
        base = root/folder
        require(base.is_dir() and {p.name for p in base.iterdir()} == names.keys(),
                f"incomplete or unexpected comparisons in {base}")
        for name, sides in names.items():
            receipt = base/name/"complete.json"
            receipts[str(receipt.relative_to(root))] = file_hash(receipt)
            block(root, receipt.parent, phase, count, *sides, tables)
    for variant in CPUS:
        exe = weak.executable(root, variant)
        libs = record["libraries"][variant]
        tables["builds"].append(dict(variant=variant, cpu=CPUS[variant], features=command(root, variant)[-1],
            stm_sha256=libs["stm"], backend_sha256=libs["stm_backends"],
            build_sha256=file_hash(exe.with_suffix(".json")), sha256=file_hash(exe)))
    source = unseal(decode((root/"source.json").read_bytes()))
    scripts = ("range_results.py", "weak.py", "weak.rs", "patterns.py", "challenge.py", "prepare.py", "range.md")
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp)/"tables"
        for name, data in tables.items():
            control.write(stage/(name+".csv"), data)
        require(record == check_probe(root, archived=True) and all(file_hash(root/p) == h for p, h in receipts.items()),
                "inputs changed during export")
        meta = dict(run=root.name, policy="range", base_revision=prepare.REV, source=record["source"],
                    archive=source["archive"], patches=record["patches"], probe=file_hash(root/"range-probe.json"),
                    origin={k: v for k, v in source["origin"].items() if k != "sources"},
                    receipts=receipts, drivers={name: file_hash(HERE/name) for name in scripts},
                    tables={p.name: file_hash(p) for p in sorted(stage.glob("*.csv"))})
        save(stage/"provenance.json", seal(meta))
        require(not out.exists(), "output directory already exists")
        stage.rename(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    subs = parser.add_subparsers(dest="command", required=True)
    subs.add_parser("build")
    subs.add_parser("probe")
    subs.add_parser("collect").add_argument("--repeat", action="store_true")
    subs.add_parser("export").add_argument("out", type=Path)
    args = parser.parse_args(argv)
    require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
    root = args.root.resolve()
    runner.MEASUREMENT_LOCK = root.parent/"applications/.measurement.lock"
    with runner.measurement_lock():
        if args.command == "build":
            releases(root)
        elif args.command == "probe":
            probe(root)
        elif args.command == "collect":
            collect(root, args.repeat)
        else:
            export(root, args.out.resolve())


if __name__ == "__main__":
    main()
