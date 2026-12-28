"""Reconstruct each generated read stream and check the separately timed controls."""
import argparse
from collections import defaultdict
from contextlib import contextmanager
import fcntl
import os
from pathlib import Path
from statistics import median, quantiles
import subprocess

from ..optimization import control, paired, resources
from ..records import decode, file_hash, fixed, require, seal, unseal
from ..runner import ROOT, environment, save
from . import build

CASES = [(pattern, w) for pattern in ("single", "twice", "gather", "duplicate", "early")
         for w in (8, 64, 256, 1024)]


def schedule():
    # Alternate the direction for each cyclic shift. With five binaries
    # each position occurs exactly twice for every binary.
    for start in range(len(build.VARIANTS)):
        row = build.VARIANTS[start:] + build.VARIANTS[:start]
        for flip in (False, True):
            for variant in (row[::-1] if flip else row):
                yield 2 * start + int(flip), variant


def model(pattern, words, variant):
    """Use a position dictionary in place of the implementation's log scans."""
    require((pattern, words) in CASES and variant in build.FEATURES, "unknown control")
    gather = pattern in ("gather", "duplicate", "early")
    twice = pattern in ("twice", "gather", "duplicate")
    early = pattern == "early"
    if gather:
        indices = [i//2 if pattern == "duplicate" else i for i in range(words//2)]
        one = [slot for i, key in enumerate(indices) for slot in (i, 512 + key)]
        value = 0 if early else sum(key+1 for key in indices)
    else:
        one = list(range(words))
        value = sum(i+1 for i in one)
    stats = dict(slot_first=0, slot_hits=0, slot_entries=0, position_hits=0, rereads=0,
                 loop_prepared=0, loop_extensions=0, predictions=0, prefetched=0, revalidate_entries=0,
                 revalidate_calls=0)
    if variant == "prefetch":
        prepared = min(words, 16) if early else words
        stats.update(loop_prepared=prepared, predictions=prepared//2 if gather else 0)
    slots, seen = {}, set()
    for cycle in range(1 + int(twice)):
        for i, slot in enumerate(one[:2] if early else one):
            position = slots.get(slot)
            prior = position is not None
            stats["slot_hits" if prior else "slot_first"] += 1
            predict = variant in ("position", "ordered") and cycle and i < len(slots)
            hit = predict and position == i
            if predict:
                stats["slot_entries"] += 1
            if hit:
                stats["position_hits"] += 1
            elif slot % 64 in seen:
                stats["slot_entries"] += position+1 if prior else len(slots)
            if variant == "prefetch" and not cycle:
                stats["prefetched"] += 1
            elif prior and (hit or variant == "reread" or (variant == "selective" and cycle)):
                stats["rereads"] += 1
            else:
                stats["revalidate_entries"] += len(slots)
                stats["revalidate_calls"] += 1
            if not prior:
                seen.add(slot % 64)
                slots[slot] = len(slots)
    reps = 10_000 if early else min(100_000, max(16, 8_000_000 // words**2))
    return dict(pattern=pattern, words=words, reps=reps, value=value*(1+int(twice)), **stats)


def check(variant, rows):
    for row, (pattern, words) in zip(rows, CASES, strict=True):
        paired.check_options(row, variant)
        expected = model(pattern, words, variant)
        require(all(type(row[k]) is type(v) and row[k] == v for k, v in expected.items()),
                f"unexpected control results {variant}/{pattern}/{words}")
        require(type(row["elapsed_ns"]) is int and row["elapsed_ns"] > 0, "empty timing")


@contextmanager
def window(path, expected=None):
    """Keep the opening evidence even if the second HX90 check fails."""
    require(not path.exists(), "measurement already recorded")
    before = environment()
    save(path.with_suffix(".before.json"), seal(before))
    record = dict(before=before)
    try:
        initial = fixed(before)
        require(expected is None or expected == initial, "different initial HX90 settings")
        yield
    except BaseException as error:
        record["failure"] = repr(error)
        raise
    finally:
        try:
            record["after"] = environment()
        except BaseException as error:
            record["snapshot_error"] = repr(error)
            raise
        finally:
            save(path, seal(record))
    require(initial == fixed(record["after"]), "HX90 settings changed")


def snapshot(path):
    record = unseal(decode(path.read_bytes()))
    require(record.keys() == {"before", "after"} and
            unseal(decode(path.with_suffix(".before.json").read_bytes())) == record["before"]
            and fixed(record["before"]) == fixed(record["after"]), "incomplete or different HX90 evidence")
    return fixed(record["before"])


def settings(root):
    initial = snapshot(root/"stack-environment.json")
    require(initial == snapshot(root/"loops/environment.json"), "different control settings")
    return initial


def collect(root, fd):
    programs = build.verify(root)
    directory = root/"loops"
    directory.mkdir()
    records = []
    with window(directory/"environment.json", snapshot(root/"stack-environment.json")):
        for rep, variant in schedule():
            name = f"{rep:02}-{variant}.jsonl"
            path = directory/name
            with path.open("xb") as out:
                subprocess.run(["taskset", "-c", "2", root/"bin"/variant/"ss_search", "loops"],
                               check=True, stdout=out, timeout=120, pass_fds=(fd,))
            check(variant, [decode(line) for line in path.read_bytes().splitlines()])
            records.append((name, file_hash(path)))
    require(programs == build.verify(root), "controls changed")
    save(directory/"manifest.json", seal(dict(binaries=programs, records=records,
         snapshots=file_hash(directory/"environment.json"), stacks=file_hash(root/"stack-environment.json"),
         resources=file_hash(root/"resources/manifest.json"),
         script=file_hash(__file__))))


def measure_stacks(root, fd):
    path = root/"stack-environment.json"
    require(not path.exists() and not (root/"resources").exists(), "use an empty stack directory")
    with window(path):
        resources.run(root, fd, variants=build.VARIANTS, binaries=build.binaries, generated=True)


def generated_stacks(root, out):
    directory = root/"resources"
    meta = unseal(decode((directory/"manifest.json").read_bytes()))
    reference, result = {}, []
    patterns = ("single", "twice", "gather", "early")
    for variant in build.VARIANTS:
        batches = [resources.watermarks(directory/f"loops-{variant}-{fill}.log", meta)
                   for fill in (0xA5, 0x5A)]
        for pattern, first, second in zip(patterns, *batches, strict=True):
            a, b = first.pop("touched_bytes"), second.pop("touched_bytes")
            require(first == second and first["pattern"] == pattern and
                    0 < min(a, b) <= max(a, b) < 508 * 1024, "inconsistent generated stack measurements")
            paired.check_options(first, variant)
            expected = 511 * 512 // 2 if pattern == "early" else model(pattern, 1024, variant)["value"]
            require((first["capacity"], first["writes"], first["value"]) == (1024, 0, expected),
                    "different generated probe")
            info = dict(first, touched_bytes=max(a, b))
            base = reference.setdefault(pattern, info)
            ratios = {k+"_ratio": info[k]/base[k] for k in ("scratch_bytes", "store_bytes", "touched_bytes")}
            result.append(dict(variant=variant, **info, fill_a5=a, fill_5a=b, **ratios))
    control.write(out/"generated.csv", result)
    return result


def stacks(root, out):
    snapshot(root/"stack-environment.json")
    footprint, code = resources.report(root, out, variants=build.VARIANTS, binaries=build.binaries)
    return footprint + generated_stacks(root, out), code


def report(root, out):
    directory = root/"loops"
    meta = unseal(decode((directory/"manifest.json").read_bytes()))
    settings(root)
    require(meta["binaries"] == build.verify(root) and meta["script"] == file_hash(__file__)
            and meta["snapshots"] == file_hash(directory/"environment.json")
            and meta["stacks"] == file_hash(root/"stack-environment.json")
            and meta["resources"] == file_hash(root/"resources/manifest.json"),
            "control environment or binary differs")
    times = defaultdict(list)
    paths = {p.name for p in directory.glob("*.jsonl")}
    for (rep, variant), (name, digest) in zip(schedule(), meta["records"], strict=True):
        require(name == f"{rep:02}-{variant}.jsonl" and file_hash(directory/name) == digest,
                "wrong control execution")
        paths.remove(name)
        data = [decode(line) for line in (directory/name).read_bytes().splitlines()]
        check(variant, data)
        for row in data:
            times[variant, row["pattern"], row["words"]].append(row["elapsed_ns"]/row["reps"])
    require(not paths, "unexpected control data")
    rows = []
    for pattern, words in CASES:
        base = times["baseline", pattern, words]
        for variant in build.VARIANTS:
            samples = times[variant, pattern, words]
            ratios = [a/b for a, b in zip(base, samples, strict=True)]
            q1, mid, q3 = quantiles(ratios, n=4, method="inclusive")
            rows.append(dict(variant=variant, **model(pattern, words, variant), samples=len(samples),
                             ns=median(samples), speed=mid, q1=q1, q3=q3))
    control.write(out/"loops.csv", rows)
    return stacks(root, out)


def measure(root, fd):
    build.recorded_controller(root, live=True)
    build.verify(root)
    if not (root/"resources").exists():
        require(not (root/"loops").exists(), "missing stack records")
        measure_stacks(root, fd)
    stacks(root, root)
    if not (root/"loops").exists():
        collect(root, fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--run", action="store_true")
    args = parser.parse_args()
    if args.run:
        require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
        ROOT.mkdir(parents=True, exist_ok=True)
        with (ROOT/".measurement.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            measure(args.root, lock.fileno())
    report(args.root, args.root)


if __name__ == "__main__":
    main()
