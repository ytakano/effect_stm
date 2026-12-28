"""Build, smoke-test, measure or replay the isolated SS selection experiment.

Run from the patched source root with that root on PYTHONPATH. A relative
measurement directory is interpreted under ROOT. Rechecks need fresh directories.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
import os
from pathlib import Path

from bench.applications.records import decode, digest, file_hash, require, seal, unseal
from bench.applications.reread import build, quick, trial
from bench.applications.runner import save
from bench.stamp import paired, runner, schedule

if __package__:
    from . import bounded, challenge, contiguous, patterns
else:
    import bounded
    import challenge
    import contiguous
    import patterns

CPUS = list(range(0, 16, 2))
BUILD_CPUS = {"ordered": "2", "static": "4", "adaptive": "6"}
COMPARISONS = ("ordered-aa", "static", "adaptive", "static-adaptive")


def releases(root):
    root.mkdir(parents=True, exist_ok=True)
    source = build.shared.freeze(root)
    with ThreadPoolExecutor(max_workers=len(BUILD_CPUS)) as pool:
        jobs = [pool.submit(build.release, root, name, cpu, source) for name, cpu in BUILD_CPUS.items()]
        for job in jobs:
            job.result()
    require(build.shared.freeze(root) == source, "release source changed")


def evidence(root):
    cases = paired.checks() + paired.diagnostics()
    require(len(cases) == 100, "unexpected STAMP smoke plan")
    builds = {}
    for candidate in ("static", "adaptive"):
        paths = {side: root/"bin"/name/"stm-bench" for side, name in quick.paired.order(candidate, False)}
        pair = quick.binaries(paths, candidate, True)
        require(builds.setdefault("ordered", pair["left"]) == pair["left"], "changed ordered release")
        builds[candidate] = pair["right"]
    paired.check_builds("static-adaptive", dict(left=builds["static"], right=builds["adaptive"]))
    return dict(builds=builds, source=file_hash(root/"source.json"), cpus=CPUS,
                checks_per_build=len(cases), plan=digest(cases))


def preflight(root):
    path = root/"preflight.json"
    require(not path.exists(), "preflight already recorded")
    before = evidence(root)
    affinity = os.sched_getaffinity(0)
    try:
        # Unlike the timed commands, smoke discovers worker CPUs from its initial affinity.
        os.sched_setaffinity(0, CPUS)
        require(os.sched_getaffinity(0) == set(CPUS), "smoke requires CPUs 0,2,...,14")
        for name, info in before["builds"].items():
            paired.smoke(root/"bin"/name/"stm-bench", info)
    finally:
        os.sched_setaffinity(0, affinity)
    require(before == evidence(root), "release changed during smoke")
    save(path, seal(dict(evidence=before, finished=datetime.now(UTC).isoformat())))


def check_preflight(root):
    record = unseal(decode((root/"preflight.json").read_bytes()))
    require(record["evidence"] == evidence(root), "preflight binaries, schedule or sources changed")


def model_policy(policy):
    return bounded.POLICY if policy == "contiguous" else policy


def challenge_driver(policy):
    require(policy in (*challenge.POLICIES, bounded.POLICY), "unknown challenge policy")
    return bounded if policy == bounded.POLICY else challenge


def verify(root, directory):
    micro = directory/"complete.json"
    screen = (directory/"complete.gz").is_file()
    require(micro.is_file() != screen, f"missing or ambiguous completion record in {directory}")
    if screen:
        quick.process(root, directory)
    else:
        record = unseal(decode(micro.read_bytes()))
        if "candidate" in record["binding"]:
            require("left" not in record and "right" not in record, "ambiguous synthetic trial")
            trial.verify(root, directory)
        else:
            sides = record.get("left"), record.get("right")
            require(sides in [schedule.variants(c) for c in COMPARISONS[1:]], "unknown pattern comparison")
            binding = record["binding"]
            probe = challenge_driver(binding["policy"]) if "extension" in binding else patterns
            probe.verify(root, directory)
    print("verified", directory)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("build")
    commands.add_parser("pattern-build")
    commands.add_parser("challenge-build").add_argument(
        "policy", choices=(*challenge.POLICIES, bounded.POLICY, "contiguous"))
    for name in ("patterns", "challenge"):
        probe = commands.add_parser(name)
        probe.add_argument("comparison", choices=COMPARISONS[1:])
        probe.add_argument("directory", type=Path)
        probe.add_argument("--pairs", type=int, default=6, choices=(6, 12))
    commands.add_parser("preflight", aliases=["smoke"])
    loops = commands.add_parser("loops")
    loops.add_argument("candidate", choices=COMPARISONS[1:])
    screen = commands.add_parser("quick")
    screen.add_argument("comparison", choices=COMPARISONS)
    screen.add_argument("stage", choices=("main", "guard", "vacation", "full", "scaling"))
    for sub in (loops, screen):
        sub.add_argument("directory", type=Path)
        sub.add_argument("--pairs", type=int, default=6, choices=quick.PAIRS)
    screen.add_argument("--only", action="append", metavar="SUITE:APP:INPUT:METHOD:WORKERS",
                        help="repeat to select a subset, e.g. short:read8:-:ss:1")
    screen.add_argument("--long", action="store_true", help="use two-second STAMP runs")
    commands.add_parser("verify").add_argument("directories", nargs="*", type=Path)
    args = parser.parse_args(argv)
    root = args.root.resolve()
    runner.MEASUREMENT_LOCK = root.parent/"applications/.measurement.lock"
    require(set(COMPARISONS) <= set(quick.COMPARISONS), "use the patched selection source on PYTHONPATH")
    if args.command in ("build", "pattern-build", "patterns", "challenge-build", "challenge",
                        "preflight", "smoke", "verify"):
        with runner.measurement_lock():
            if args.command == "build":
                releases(root)
            elif args.command == "pattern-build":
                build.shared.freeze(root)
                for name in BUILD_CPUS:
                    patterns.build(root, name)
            elif args.command == "challenge-build":
                probe = challenge_driver(model_policy(args.policy))
                for name in BUILD_CPUS:
                    if args.policy == "contiguous":
                        contiguous.build(root, name)
                    else:
                        probe.build(root, name, args.policy)
                    print(name, len(probe.diagnose(root, name)), "diagnostics passed", flush=True)
            elif args.command in ("patterns", "challenge"):
                check_preflight(root)
                left, right = schedule.variants(args.comparison)
                probe = patterns
                if args.command == "challenge":
                    meta = challenge.executable(root, left).with_suffix(".json")
                    probe = challenge_driver(unseal(decode(meta.read_bytes()))["policy"])
                probe.collect(root, root/args.directory, left, right, args.pairs)
            elif args.command == "verify":
                check_preflight(root)
                print("verified", root/"preflight.json")
                for directory in args.directories:
                    verify(root, root/directory)
            else:
                preflight(root)
        return
    # These two entry points acquire the same lock and pass it to their timed children.
    check_preflight(root)
    directory = root/args.directory
    if args.command == "loops":
        trial.collect(root, args.candidate, directory, args.pairs)
    else:
        quick.run(root, directory, comparison=args.comparison, stage=args.stage,
                  pairs=args.pairs, long=args.long, only=args.only)


if __name__ == "__main__":
    main()
