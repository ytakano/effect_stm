"""Measure, resume or replay the fixed set of SS read comparisons."""
import argparse
import os
from pathlib import Path
import subprocess
import sys

from ..optimization import aggregate, build as shared, control, evidence, prefix, short
from ..records import decode, encode, file_hash, fixed, require, seal, unseal
from ..runner import environment, save
from . import build, controls

TABLES = ("artifacts", "code", "decisions", "environment", "footprint", "generated", "loops", "precision-12",
          "reserve", "short", "stages", "stamp", "verdict")


def methods(root, *, create=False):
    paths = set(build.script_paths())
    for directory in (Path("bench/stamp"), build.BASE, build.BASE/"local", shared.HERE):
        paths.update(p for p in directory.glob("*.py") if not p.name.startswith("test_"))
    paths.update(build.HERE/name for name in ("__init__.py", "controls.py", "experiment.py"))
    paths.update(shared.HERE/name for name in ("prefix.py", "aggregate.py", "resources.py", "stats.py",
                 "environment.py", "control.py", "watermark.gdb", "protocol.md", "selection.md", "scope.md"))
    paths.add(Path("bench/evaluation/recording.c"))
    archive = root/"methods.tar.gz"
    if create and not archive.exists():
        require(not (root/"short").exists() and not (root/"stamp").exists(),
                "cannot create a retrospective method archive")
        evidence.stream(archive, sorted(paths))
    evidence.inspect(archive, {str(p): file_hash(p) for p in paths})
    return file_hash(archive)


def check_extent(root, comparisons, required):
    if required == 12:
        for case in comparisons:
            require(not (root/"stamp"/case/"completion-24.gz").exists() and
                    not (root/"short"/case/"complete-24.json").exists(), f"unplanned extension of {case}")


def summarize(root, out, pairs, through, *, capture=False):
    programs = build.verify(root)
    method = methods(root)
    comparisons = build.COMPARISONS[:build.COMPARISONS.index(through)+1]
    out.mkdir(exist_ok=True, parents=True)
    decisions, _, required = aggregate.measurements(root, out, pairs, comparisons, protocol=build.PROTOCOL,
                                                   capture=capture)
    check_extent(root, comparisons, required)
    control.write(out/"artifacts.csv", list(aggregate.artifacts(
        root, comparisons, binaries=programs, protocol=build.PROTOCOL)))
    footprint, code = controls.report(root, out)
    require(controls.settings(root) == short.manifest(root, "aa")[1], "different A/A and control settings")
    if through == "aa":
        print("A/A", sum(d["accurate"] for d in decisions), "of 60 within tolerances", flush=True)
        return required
    verdicts = list(aggregate.final_verdict(decisions, footprint, code, candidates=comparisons[1:],
                                            expected_probes=12))
    control.write(out/"verdict.csv", verdicts)
    for result in verdicts:
        [main] = [r for r in decisions if r["comparison"] == result["comparison"] and r["role"] == "primary"]
        print(encode(dict(result, primary=main["decision"], speed=main["speed_median"],
                          p99=main["p99_median"])), flush=True)
    require(pairs == required, "wrong pair count")
    files = {name: file_hash(out/f"{name}.csv") for name in TABLES}
    info = seal(dict(run=root.name, pairs=pairs, comparisons=list(comparisons), methods=method,
                     plan=programs["plan"], tables=files))
    (out/"summary.json").write_text(encode(info)+"\n")
    return required


def collect(root, comparison, pairs):
    directory = root/"stamp"/comparison
    variant = "baseline" if comparison == "aa" else comparison
    if (directory/f"completion-{pairs}.gz").is_file():
        return
    require(fixed(environment()) == controls.settings(root), "different controller settings")
    action = "resume" if (directory/"manifest.gz").exists() else "run"
    require(action == "resume" or not directory.exists() or not any(directory.iterdir()),
            "incomplete STAMP preflight, inspect the original evidence before restarting")
    print(f"Starting {comparison} ({pairs} pairs)", flush=True)
    subprocess.run([sys.executable, "-B", "-m", "bench.applications.optimization.short",
                    "run", root, comparison, "--pairs", str(pairs)], check=True)
    subprocess.run([sys.executable, "-B", "bench/stamp/paired.py", action, directory,
                    "--candidate", comparison, "--pairs", str(pairs),
                    "--left", root/"bin/baseline/stm-bench", "--right", root/"bin"/variant/"stm-bench"],
                   check=True)


def precision(root):
    # While pair 13 or later is unfinished, a replay expecting exactly
    # twelve pairs must reject the extra files. Resume the selected extent,
    # then recompute the stopping decision from the sealed prefix.
    initial = root/"initial-aa.json"
    if initial.exists():
        first = prefix.check(root, protocol=build.PROTOCOL)
        required = unseal(decode(initial.read_bytes()))["required_pairs"]
    else:
        for suite in ("short", "stamp"):
            require(all(p.name == "aa" for p in (root/suite).glob("*")), "missing initial A/A evidence")
        require(not any((root/"short/aa").glob("*short-1[2-9].*")) and
                not any((root/"short/aa").glob("*short-2*")) and
                not (root/"stamp/aa/group-1152.gz").exists() and
                not (root/"stamp/aa/completion-24.gz").exists() and
                not (root/"short/aa/complete-24.json").exists(), "missing A/A seal at extension")
        collect(root, "aa", 12)
        required = summarize(root, root/"aa-12", 12, "aa", capture=True)
        first = prefix.check(root, protocol=build.PROTOCOL, pairs=required)
    if required == 24:
        collect(root, "aa", 24)
    check_extent(root, ("aa",), required)
    replayed = summarize(root, root/f"aa-{required}", required, "aa")
    require(replayed == required and first == prefix.check(root, protocol=build.PROTOCOL),
            "changed A/A decision")
    return required, first


def run(root, through):
    require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
    build.recorded_controller(root, live=True)
    build.verify(root)
    method = methods(root, create=True)
    shared.freeze(root)
    controls.report(root, root)
    require(fixed(environment()) == controls.settings(root), "different measurement and control settings")
    required, first = precision(root)
    for comparison in build.COMPARISONS[1:build.COMPARISONS.index(through)+1]:
        require(methods(root) == method and first == prefix.check(root, protocol=build.PROTOCOL),
                "changed methods or A/A")
        collect(root, comparison, required)
        summarize(root, root/f"through-{comparison}", required, comparison)
    shared.freeze(root)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("run", "replay"))
    parser.add_argument("root", type=Path)
    parser.add_argument("--through", choices=build.COMPARISONS, default=build.COMPARISONS[-1])
    parser.add_argument("--out", type=Path)
    parser.add_argument("--pairs", type=int, choices=(12, 24))
    args = parser.parse_args()
    if args.action == "run":
        require(args.out is None and args.pairs is None, "the A/A result selects the sample count")
        run(args.root, args.through)
    else:
        require(args.out is not None and not args.out.exists() and
                args.out.resolve() != (build.HERE/"data").resolve(), "specify a new output directory")
        pairs = args.pairs or (24 if (args.root/"stamp/aa/completion-24.gz").exists() else 12)
        summarize(args.root, args.out, pairs, args.through)
        if args.through == build.COMPARISONS[-1]:
            published = build.HERE/"data/summary.json"
            if published.exists() and unseal(decode(published.read_bytes()))["run"] == args.root.name:
                for name in ("summary.json", *(f"{s}.csv" for s in TABLES)):
                    require((args.out/name).read_bytes() == (published.parent/name).read_bytes(),
                            f"published data changed: {name}")


if __name__ == "__main__":
    main()
