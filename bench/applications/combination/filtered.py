"""Repeat the short screen for the single improved combination using the original thresholds."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.reread import build, quick, trial
from bench.applications.runner import save
from bench.stamp import paired, runner
import decision
import evidence
import export
import prepare
import screen

TARGET = screen.TRIPLE
NAMES = ("aa", TARGET)
FILES = ("experiment.patch", "filter.patch", "filtered.md", "filtered.py", "decision.py", "prepare.py", "screen.py")


def verify(root, start):
    with tempfile.TemporaryDirectory() as tmp:
        expected = Path(tmp)/"src"
        prepare.materialize(expected)
        subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"], cwd=expected,
                       input=(prepare.HERE/"filter.patch").read_bytes(), check=True)
        files = {Path(p) for p in build.shared.sources()}
        for pattern in ("crates/**/*.rs", "bench/**/*.py"):
            files.update(p.relative_to(expected) for p in expected.glob(pattern))
            files.update(Path().glob(pattern))
        for f in files:
            require((expected/f).read_bytes() == f.read_bytes(), f"different filtered source {f}")
    info = unseal(decode((root/"source.json").read_bytes()))
    require(info["origin"]["sources"] == build.shared.sources(), "different release inputs")
    paths, builds = quick.compare_builds(root, TARGET, True, "baseline")
    record = dict(builds=builds, source=file_hash(root/"source.json"),
                  files={name: file_hash(prepare.HERE/name) for name in FILES})
    path = root/"filtered.json"
    if start:
        require(build.shared.freeze(root) == record["source"], "different release")
        if not path.exists():
            save(path, seal(record))
    require(record == unseal(decode(path.read_bytes())), "changed filtered screen")
    return paths, builds


def plan(root):
    for stage in ("main", "guard"):
        for name in NAMES:
            yield f"{stage}-{name}", dict(stage=stage, comparison=name, pairs=6, long=False)
    for stage in ("main", "guard"):
        keys = {k for name in NAMES for k, r in decision.initial(root, stage, name).items()
                if decision.misses(r, stage == "main" and name != "aa")}
        if keys:
            for name in NAMES:
                yield f"check-{stage}-{name}", dict(stage=stage, comparison=name, pairs=12,
                    long=any(k[0] == "stamp" for k in keys), only=[list(k) for k in sorted(keys)])


def decisions(summary):
    for stage in ("main", "guard"):
        for key, initial in summary[stage+"-"+TARGET].items():
            prefix = ("check-" if key in summary.get("check-"+stage+"-aa", {}) else "") + stage + "-"
            row = summary[prefix+TARGET][key]
            noise = decision.misses(summary[prefix+"aa"][key])
            issues = decision.misses(row, stage == "main")
            yield dict(stage=stage, **row, initially=" ".join(decision.misses(initial, stage == "main")),
                       aa=" ".join(noise), issues=" ".join(issues),
                       screen="hold" if noise else "stop" if issues else "advance")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("stage", choices=("preflight", "run", "replay"))
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    root = args.root.resolve()
    collect = args.stage == "run"
    runner.MEASUREMENT_LOCK = prepare.HERE.parents[2]/"results/applications/.measurement.lock"
    paths, builds = verify(root, args.stage == "preflight")
    if args.stage == "preflight":
        require(os.sched_getaffinity(0) == set(range(0, 16, 2)), "expected eight physical CPUs")
        with runner.measurement_lock():
            for side in paired.SIDES:
                paired.smoke(paths[side], builds[side])
        return
    if not collect and not args.out:
        parser.error("use replay with --out")
    micro = root/"micro"/TARGET
    if collect:
        require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
        screen.micro(root, TARGET)
    else:
        trial.verify(root, micro)
    receipts = [micro/"complete.json"]
    tables = dict(pairs=[], medians=[], stamp=[], reserve=[], loops=export.rows(micro/"loops.csv"))
    require(all(r["variant"] == TARGET and r["pairs"] == "6" for r in tables["loops"]), "wrong loop probes")
    summary = {}
    for block, options in plan(root):
        directory = root/"quick"/block
        require(collect or directory.is_dir(), "missing comparison")
        screen.sample(root, block, **options)
        receipts.append(directory/"complete.gz")
        common = export.labels(block, options)
        values = export.rows(directory/"pairs.csv")
        summary[block] = decision.summarize(values, options)
        tables["pairs"].extend(dict(**common, **r) for r in values)
        tables["medians"].extend(dict(**common, **r) for r in summary[block].values())
        tables["stamp"].extend(evidence.absolute(directory, block, options))
        if options["stage"] == "main":
            tables["reserve"].extend(evidence.reservation(directory, block, options))
    require({p.parent for p in receipts[1:]} == set((root/"quick").iterdir()), "unexpected blocks")
    tables["decisions"] = list(decisions(summary))
    tables["windows"] = export.windows(root, receipts)
    tables["hashes"] = [dict(path=str(p.relative_to(root)), sha256=file_hash(p))
                        for p in (root/"filtered.json", *receipts)]
    if not collect:
        export.write(args.out, tables)


if __name__ == "__main__":
    main()
