"""Collect a short, ordered set of independent build comparisons from the isolated tree."""
import argparse
import os
from pathlib import Path

from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.runner import save
from bench.applications.reread import quick, trial
from bench.stamp import runner, paired as stamp
from build import COMBOS, CONTROLS, HERE, VARIANTS, build
from prepare import verify
import updates

TRIPLE = "compact-ordered-prefetch"
PAIRS = tuple(v for v in COMBOS if v != TRIPLE)
DIRECT = tuple((v, TRIPLE) for v in PAIRS)
ORDER = ("aa", *COMBOS, *CONTROLS)
SYNTHETIC = (*[(VARIANTS[0], name) for name in VARIANTS[1:]], *DIRECT)
MEASUREMENT = ("protocol.md", "experiment.patch", "build.py", "prepare.py", "screen.py",
               "updates.py", "writes.rs", "decision.py")


def manifest(root, start=False):
    source = file_hash(root/"source.json")
    origin = unseal(decode((root/"source.json").read_bytes()))
    require(origin["archive"] == file_hash(root/"source.tar.gz"), "changed release inputs")
    evidence = {}
    for name in VARIANTS:
        directory = root/"bin"/name
        meta = directory/"build.json"
        info = unseal(decode(meta.read_bytes()))
        probe = root/"writes"/(name+".json")
        writes = unseal(decode(probe.read_bytes()))
        require(info["source"] == source == writes["source"] and
                info["variant"] == name == writes["variant"] and
                info["features"] == build.FEATURES[name] and
                info["identity"] == stamp.identity(directory/"stm-bench") and
                info["coverage"]["binary_sha256"] == info["identity"]["binary_sha256"] and
                writes["release"] == file_hash(meta) and writes["probe"] == file_hash(HERE/"writes.rs") and
                writes["executable"] == file_hash(root/"writes"/name), "foreign binary or write probe")
        require(all(Path(k).name == k and file_hash(directory/k) == sha
                    for k, sha in info["artifacts"].items()), "changed release evidence")
        evidence[name] = [file_hash(meta), file_hash(probe)]
    record = dict(run=root.name, source=source, binaries=evidence, steps=list(ORDER),
                  files={name: file_hash(HERE/name) for name in MEASUREMENT})
    path = root/"comparison.json"
    if start:
        verify()
        require(build.shared.freeze(root) == source, "release inputs changed")
        if not path.exists():
            save(path, seal(record))
    require(record == unseal(decode(path.read_bytes())), "changed study or executable")


def micro(root, name):
    directory = root/"micro"/name
    if not directory.exists():
        trial.collect(root, name, directory, 6)
    else:
        trial.verify(root, directory)


def update(root, left, right, *, collect):
    out = root/"updates"/f"{left}-to-{right}"
    binaries = {v: root/"writes"/v for v in (left, right)}
    return updates.run(out, binaries, collect and not out.exists())


def sample(root, ident, **options):
    directory = root/"quick"/ident
    print(ident, flush=True)
    if not directory.exists():
        quick.run(root, directory, **options)
    else:
        require(runner.read(directory/"options.gz") == options, "different schedule")
        quick.process(root, directory)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("stage", choices=("preflight", "synthetic", "main", "direct", "guard", "confirm"))
    parser.add_argument("names", nargs="*")
    args = parser.parse_args()
    root = args.root.resolve()
    runner.MEASUREMENT_LOCK = HERE.parents[2]/"results/applications/.measurement.lock"
    cpus = set(range(0, 16, 2)) if args.stage == "preflight" else {0}
    require(os.sched_getaffinity(0) == cpus, f"expected CPU mask {sorted(cpus)}")
    manifest(root, start=True)
    if args.stage == "preflight":
        with runner.measurement_lock():
            for v in VARIANTS:
                path = root/"bin"/v/"stm-bench"
                stamp.smoke(path, stamp.identity(path))
        return
    if args.stage == "confirm":
        from decision import confirm
        for ident, opts in confirm(root):
            if not args.names or ident in args.names:
                sample(root, ident, **opts)
        return
    if args.stage == "direct":
        for left, right in DIRECT:
            sample(root, f"direct-{left}", comparison=right, left=left, stage="main", pairs=6, long=False)
        return
    allowed = {"synthetic": VARIANTS[1:], "main": ORDER, "guard": ("aa", *COMBOS)}[args.stage]
    names = args.names or allowed
    require(len(set(names)) == len(names) and set(names) <= set(allowed), "invalid screening options")
    if args.stage == "synthetic":
        for name in names:
            micro(root, name)
            update(root, "baseline", name, collect=True)
        if not args.names:
            for left, right in DIRECT:
                update(root, left, right, collect=True)
        return
    for name in names:
        sample(root, f"{args.stage}-{name}", comparison=name, stage=args.stage, pairs=6, long=False)


if __name__ == "__main__":
    main()
