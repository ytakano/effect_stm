"""Inspect fixed probes under GDB, outside all timed blocks."""
import argparse
from pathlib import Path

from bench.applications.optimization import control, paired, resources
from bench.applications.records import decode, file_hash, require, unseal
from bench.applications.reread import controls
from bench.stamp import runner
import screen


def binaries(root, variants):
    require(variants == screen.VARIANTS, "different resource probes")
    screen.manifest(root)
    return {v: {k: file_hash(root/"bin"/v/k) for k in resources.CODE} for v in variants}


def generated(root):
    directory = root/"resources"
    meta = unseal(decode((directory/"manifest.json").read_bytes()))
    for variant in screen.VARIANTS:
        readings = [resources.watermarks(directory/f"loops-{variant}-{fill}.log", meta)
                    for fill in (0xA5, 0x5A)]
        for pattern, first, second in zip(("single", "twice", "gather", "early"), *readings, strict=True):
            a, b = first.pop("touched_bytes"), second.pop("touched_bytes")
            require(first == second and first["pattern"] == pattern and
                    0 < min(a, b) <= max(a, b) < 508*1024, "inconsistent stack measurements")
            paired.check_options(first, variant)
            expected = 511*512//2 if pattern == "early" else controls.model(pattern, 1024, variant)["value"]
            require((first["capacity"], first["writes"], first["value"]) == (1024, 0, expected),
                    "different generated probe")
            yield dict(variant=variant, **first, touched_bytes=max(a, b), fill_a5=a, fill_5a=b)


def run(root):
    runner.MEASUREMENT_LOCK = screen.HERE.parents[2]/"results/applications/.measurement.lock"
    with runner.measurement_lock(), controls.window(root/"stack-environment.json"):
        resources.run(root, runner.PASS_FDS[0], variants=screen.VARIANTS, binaries=binaries, generated=True)


def report(root, out):
    settings = controls.snapshot(root/"stack-environment.json")
    require(settings == controls.snapshot(root/"micro"/screen.TRIPLE/"environment.json"),
            "different probe settings")
    out.mkdir(parents=True)
    resources.report(root, out, variants=screen.VARIANTS, binaries=binaries)
    control.write(out/"generated.csv", list(generated(root)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    command = parser.add_mutually_exclusive_group(required=True)
    command.add_argument("--run", action="store_true")
    command.add_argument("--out", type=Path)
    args = parser.parse_args()
    if args.run:
        run(args.root.resolve())
    else:
        report(args.root.resolve(), args.out)
