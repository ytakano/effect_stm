"""Build just one pair of releases and screen the generated DSL before STAMP."""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from statistics import median
import os
import subprocess
from tempfile import TemporaryDirectory

from bench.stamp import runner as stamp
from ..optimization import build as shared, control
from ..records import decode, file_hash, require, seal, unseal
from ..runner import save
from . import build, controls, quick


def release(root, candidate):
    require(not any((root/name).exists() for name in ("bin", "source.json", "source.tar.gz")),
            "choose a fresh release directory")
    root.mkdir(parents=True, exist_ok=True)
    source = shared.freeze(root)
    cpus = sorted(os.sched_getaffinity(0))
    # Keep the two link maps in independent Cargo target directories.
    with ThreadPoolExecutor(max_workers=2) as pool:
        jobs = [pool.submit(build.release, root, variant, ",".join(map(str, cpu)), source)
                for variant, cpu in zip(("baseline", candidate), (cpus[::2], cpus[1::2] or cpus), strict=True)]
        for job in jobs:
            job.result()
    require(shared.freeze(root) == source, "release inputs changed")


def run_order(candidate, pairs):
    for rep in range(pairs):
        sides = ("baseline", candidate)
        for variant in sides[::-1] if rep % 2 else sides:
            yield rep, variant


def binding(root, candidate, model=None):
    paths = dict(left=root/"bin/baseline/stm-bench", right=root/"bin"/candidate/"stm-bench")
    return dict(builds=quick.binaries(paths, candidate, True), source=file_hash(root/"source.json"),
                model=model or file_hash(controls.__file__), candidate=candidate)


def expectations(candidate):
    return {v: [controls.model(*key, v) for key in controls.CASES] for v in ("baseline", candidate)}


def replay(root, directory, *, archived_model=None):
    meta = unseal(decode((directory/"complete.json").read_bytes()))
    candidate, pairs = meta["binding"]["candidate"], meta["pairs"]
    require(candidate in build.VARIANTS[1:] and pairs in quick.PAIRS
            and meta["binding"] == binding(root, candidate, archived_model),
            "changed model, paired binaries or source")
    expected = meta["expected"]
    reference = expectations(candidate)
    require(expected.keys() == reference.keys() and expected["baseline"] == reference["baseline"]
            and (archived_model is not None or expected == reference), "changed control predictions")
    require({p.name for p in directory.glob("*.jsonl")} == meta["records"].keys(),
            "unregistered or missing control file")
    env = directory/"environment.json"
    controls.snapshot(env)
    require(meta["environment"] == file_hash(env), "changed loop environment")
    values = defaultdict(list)
    for rep, variant in run_order(candidate, pairs):
        path = directory/f"{rep:02}-{variant}.jsonl"
        require(meta["records"][path.name] == file_hash(path), "changed controls")
        rows = [decode(line) for line in path.read_bytes().splitlines()]
        for key, row, predicted, standard in zip(controls.CASES, rows, expected[variant],
                                                  reference[variant], strict=True):
            quick.paired.check_options(row, variant)
            require(predicted.keys() == standard.keys() and all(predicted[k] == standard[k] for k in
                    ("pattern", "words", "reps", "value", "slot_first", "slot_hits")),
                    "wrong control shape or result")
            require((row["pattern"], row["words"]) == key and type(row["elapsed_ns"]) is int
                    and row["elapsed_ns"] > 0 and all(type(row[k]) is type(v) and row[k] == v
                    for k, v in predicted.items()), "mismatched synthetic trace")
            values[variant, row["pattern"], row["words"]].append(row["elapsed_ns"]/row["reps"])
    require(len(meta["records"]) == 2*pairs, "unexpected control files")
    results = []
    for key, predicted in zip(controls.CASES, expected[candidate], strict=True):
        a, b = (values[(v, *key)] for v in ("baseline", candidate))
        ratio = median(x/y for x, y in zip(a, b, strict=True))
        results.append(dict(variant=candidate, **predicted, pairs=pairs,
                            left_ns=median(a), right_ns=median(b), speed=ratio))
        if key[1] == 1024:
            print(candidate, *key, f"{ratio:.3f}x")
    return results


def verify(root, directory, *, archived_model=None):
    with TemporaryDirectory() as tmp:
        path = Path(tmp)/"loops.csv"
        control.write(path, replay(root, directory, archived_model=archived_model))
        require(path.read_bytes() == (directory/"loops.csv").read_bytes(), "changed control summary")


def collect(root, candidate, directory, pairs):
    require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
    start = binding(root, candidate)
    directory.mkdir(parents=True)
    env = directory/"environment.json"
    records = {}
    with stamp.measurement_lock(), controls.window(env):
        for rep, variant in run_order(candidate, pairs):
            path = directory/f"{rep:02}-{variant}.jsonl"
            with path.open("xb") as out:
                subprocess.run(["taskset", "-c", "2", root/"bin"/variant/"ss_search", "loops"],
                               check=True, stdout=out, pass_fds=stamp.PASS_FDS, timeout=120)
            controls.check(variant, [decode(line) for line in path.read_bytes().splitlines()])
            records[path.name] = file_hash(path)
    require(start == binding(root, candidate), "changed binaries")
    save(directory/"complete.json", seal(dict(binding=start, pairs=pairs, records=records, environment=file_hash(env),
                                              expected=expectations(candidate))))
    control.write(directory/"loops.csv", replay(root, directory))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    compile_pair, loops, check = (commands.add_parser(name) for name in ("build", "loops", "replay"))
    for command in (compile_pair, loops, check):
        command.add_argument("root", type=Path)
    for command in (compile_pair, loops):
        command.add_argument("--candidate", choices=build.VARIANTS[1:], required=True)
    for command in (loops, check):
        command.add_argument("directory", type=Path)
    loops.add_argument("--pairs", type=int, default=6, choices=quick.PAIRS)
    args = parser.parse_args()
    if args.action == "build":
        release(args.root, args.candidate)
    elif args.action == "loops":
        collect(args.root, args.candidate, args.directory, args.pairs)
    else:
        verify(args.root, args.directory)


if __name__ == "__main__":
    main()
