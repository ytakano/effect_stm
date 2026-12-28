"""Collect or verify just the fixed-size SS-STM microbenchmarks."""
import argparse
import fcntl
import hashlib
from itertools import islice
import os
from pathlib import Path
import time

from ..local import audit
from ..records import decode, file_hash, fixed, require, seal, unseal
from ..runner import ROOT, environment, save
from . import build, paired


def schedule(comparison, pairs):
    """Stop before paired.schedule begins constructing local-search jobs."""
    require(comparison in paired.SHORT_COMPARISONS and pairs in (12, 24), "unknown short plan")
    for rep, (name, plan) in zip(range(pairs), islice(paired.schedule(comparison, pairs), pairs),
                                 strict=True):
        require(name == f"short-{rep:02}" and plan["stage"] == "short" and plan["rep"] == rep,
                "short schedule changed")
        yield name, plan


def hashes(directory, comparison, pairs):
    return {name+".jsonl": file_hash(directory/(name+".jsonl")) for name, _ in schedule(comparison, pairs)}


def block_tag(plan, tag, prefix):
    return prefix["manifest"] if prefix and plan["rep"] < 12 else tag


def blocks(root, directory, comparison, pairs, tag, settings, prefix=None):
    previous = 0
    for name, plan in schedule(comparison, pairs):
        source = block_tag(plan, tag, prefix)
        rows, retries, start, end = paired.replay_block(root, directory/(name+".jsonl"), plan,
                                                       source, settings)
        require(previous <= start, "overlapping short blocks")
        previous = end
        yield plan, rows, retries


def original(root, settings):
    """Validate the old ledger once. Only the short blocks enter the new sample."""
    directory = root/"local/aa"
    tag, old_settings = paired.manifest(root, "aa")
    require(old_settings == settings and not list(directory.glob("*.pending")), "invalid original run")
    raw = paired.closing(directory, "aa", 12).read_bytes()
    proof = unseal(decode(raw))
    sample = hashes(directory, "aa", 12)
    require(proof["manifest"] == tag and proof["pairs"] == 12 and
            proof["blocks"].keys() == {name+".jsonl" for name, _ in paired.schedule("aa", 12)} and
            {k: v for k, v in proof["blocks"].items() if k.startswith("short-")} == sample,
            "original short sample changed")
    for _ in blocks(root, directory, "aa", 12, tag, settings):
        pass
    return dict(manifest=tag, receipt=hashlib.sha256(raw).hexdigest(), blocks=sample)


def config(root, comparison):
    require(not list((root/"short").glob("*/fatal-*.json")), "correctness failure in this experiment")
    if (root/"reread.json").exists():
        from ..reread import build as readers
        binding = readers.binding(root, comparison)
    else:
        require(comparison in paired.COMPARISONS, "missing reread build specification")
        binding = paired.binding(root)
        binding["scripts"].update(audit.hashes([build.HERE/name for name in ("short.py", "scope.md")]))
    return dict(schema=1, suite="short", comparison=comparison, run=root.name, binding=binding,
                plan={name: plan["checksum"] for name, plan in schedule(comparison, 24)})


def read_manifest(root, comparison):
    box = decode((root/"short"/comparison/"manifest.json").read_bytes())
    actual = unseal(box)
    settings = actual.pop("environment")
    prefix = actual.pop("prefix")
    require(actual == config(root, comparison) and fixed(settings) == settings,
            "short schedule, executable, environment or sources differ")
    if prefix is not None:
        require(comparison == "aa" and prefix["blocks"] == hashes(root/"short/aa", "aa", 12),
                "changed imported prefix")
    return box["checksum"], settings, prefix


def manifest(root, comparison):
    return read_manifest(root, comparison)[:2]


def receipt(directory, comparison, pairs, tag, prefix):
    return dict(manifest=tag, pairs=pairs, prefix=prefix, blocks=hashes(directory, comparison, pairs))


def check_receipt(directory, comparison, pairs, tag, prefix):
    proof = unseal(decode(paired.closing(directory, comparison, pairs).read_bytes()))
    require(proof == receipt(directory, comparison, pairs, tag, prefix), "changed short sample")
    return proof["blocks"]


def replay(root, comparison, pairs):
    directory = root/"short"/comparison
    tag, settings, prefix = read_manifest(root, comparison)
    allowed = check_receipt(directory, comparison, pairs, tag, prefix)
    if pairs == 24 and (comparison == "aa" or paired.closing(directory, comparison, 12).exists()):
        check_receipt(directory, comparison, 12, tag, prefix)
    if pairs == 12 and paired.closing(directory, comparison, 24).exists():
        allowed = check_receipt(directory, comparison, 24, tag, prefix)
    require(not list(directory.glob("*.pending")) and
            {p.name for p in directory.glob("*.jsonl")} == allowed.keys(), "unfinished or extra short blocks")
    yield from blocks(root, directory, comparison, pairs, tag, settings, prefix)


def import_blocks(root, directory, prefix):
    # Publish the manifest only after all copies match the sealed source.
    directory.mkdir(parents=True, exist_ok=True)
    for name, expected in prefix["blocks"].items():
        path = directory/name
        pending = path.with_suffix(".pending")
        if pending.exists():
            require(not path.exists(), "duplicate imported block")
            pending.replace(directory/f"interrupted-{path.stem}-{time.time_ns()}.raw")
        if not path.exists():
            with pending.open("xb") as out:
                out.write((root/"local/aa"/name).read_bytes())
            require(file_hash(pending) == expected, "source changed during import")
            pending.replace(path)
        require(file_hash(path) == expected, "different imported block")


def measure(root, comparison, pairs, fd, import_prefix=False):
    require(not import_prefix or (comparison, pairs) == ("aa", 12), "only import the first 12 A/A pairs")
    if (root/"reread.json").exists():
        from ..reread import build as readers
        readers.recorded_controller(root, live=True)
        require(not import_prefix, "the read experiment requires a fresh A/A")
    directory = root/"short"/comparison
    initial = paired.closing(directory, comparison, 12)
    if comparison == "aa" and pairs == 24:
        require(initial.exists(), "start with the initial 12 pairs")
    require((root/"source.json").is_file(), "missing frozen inputs")
    build.freeze(root)
    path = directory/"manifest.json"
    if not path.exists():
        require(import_prefix or comparison != "aa" or not (root/"local/aa").exists(),
                "existing A/A sample requires --import-prefix")
        plan = config(root, comparison)
        settings = fixed(environment())
        prefix = original(root, settings) if import_prefix else None
        if prefix:
            import_blocks(root, directory, prefix)
        else:
            directory.mkdir(parents=True)
        save(path, seal(dict(plan, environment=settings, prefix=prefix)))
    tag, settings, prefix = read_manifest(root, comparison)
    require(not import_prefix or prefix, "cannot import over fresh measurements")
    end = paired.closing(directory, comparison, pairs)
    if end.exists():
        for _ in replay(root, comparison, pairs):
            pass
        return
    if pairs == 24 and initial.exists():
        check_receipt(directory, comparison, 12, tag, prefix)
    require(fixed(environment()) == settings, "before HX90 settings differ")
    previous = 0
    names = [name for name, _ in schedule(comparison, pairs)]
    present = {p.stem for p in directory.glob("*.jsonl")}
    partial = [p.stem for p in directory.glob("*.pending")]
    require(present == set(names[:len(present)]) and (not partial or partial == names[len(present):len(present)+1]),
            "extra, missing or duplicate short blocks")
    for name, plan in schedule(comparison, pairs):
        path = directory/(name+".jsonl")
        pending = path.with_suffix(".pending")
        source = block_tag(plan, tag, prefix)
        if pending.exists():
            if paired.replay_block(root, pending, plan, source, settings, partial=True):
                pending.replace(path)
            else:
                pending.replace(directory/f"interrupted-{name}-{time.time_ns()}.raw")
        if path.exists():
            _, _, start, last = paired.replay_block(root, path, plan, source, settings)
            require(start >= previous, "overlapping short blocks")
        else:
            require(source == tag and not import_prefix and paired.now() >= previous,
                    "missing imported block or clock reversal")
            count, retries, last = paired.collect_block(root, path, plan, tag, settings, fd)
            print(comparison, name, count, f"clock_retries={retries}", flush=True)
        previous = last
    require((tag, settings) == manifest(root, comparison) and fixed(environment()) == settings,
            "host or binary changed")
    build.freeze(root)
    if pairs == 24 and initial.exists():
        check_receipt(directory, comparison, 12, tag, prefix)
    save(end, seal(receipt(directory, comparison, pairs, tag, prefix)))


def main():
    from ..reread import build as readers
    # quick.py shares the scheduler, but only these comparisons have full manifests.
    comparisons = tuple(dict.fromkeys((*paired.COMPARISONS, *readers.COMPARISONS)))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("run", "verify"))
    parser.add_argument("root", type=Path)
    parser.add_argument("comparison", choices=comparisons)
    parser.add_argument("--pairs", choices=(12, 24), default=12, type=int)
    parser.add_argument("--import-prefix", action="store_true")
    args = parser.parse_args()
    if args.action == "verify":
        require(not args.import_prefix, "--import-prefix is only for run aa --pairs 12")
        print("verified", sum(len(rows) for _, rows, _ in replay(args.root, args.comparison, args.pairs)))
    else:
        require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
        ROOT.mkdir(exist_ok=True, parents=True)
        with (ROOT/".measurement.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            measure(args.root, args.comparison, args.pairs, lock.fileno(), args.import_prefix)


if __name__ == "__main__":
    main()
