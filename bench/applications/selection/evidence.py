"""Replay an isolated selection release and export its measurements to a new directory."""
import argparse
from collections import defaultdict
from hashlib import sha256
from pathlib import Path
from statistics import median
import subprocess
from tempfile import TemporaryDirectory

from bench.applications.optimization import control, stats
from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.reread import build, controls, trial
from bench.applications.reread.screen_results import rows
from bench.applications.runner import save
from bench.stamp import runner, schedule

if __package__:
    from . import patterns, prepare, report, run
else:
    import patterns, prepare, report, run

HERE = Path(__file__).resolve().parent
COMPARISONS = run.COMPARISONS[1:]
PHASES = (("initial", "", 6), ("recheck", "repeat-", 12))
COUNTERS = ("slot_first", "slot_hits", "slot_entries", "position_hits", "rereads", "loop_prepared",
            "loop_extensions", "predictions", "prefetched", "revalidate_calls", "revalidate_entries")


def probe_driver(policy):
    if policy == "loops":
        return "patterns", patterns
    return "challenge", run.challenge_driver(run.model_policy(policy))


def loop_tables(root, directory, labels, tables):
    trial.verify(root, directory)
    meta = unseal(decode((directory/"complete.json").read_bytes()))
    count, candidate = labels["pairs"], labels["comparison"]
    require(meta["binding"]["candidate"] == candidate and meta["pairs"] == count, "wrong loop comparison")
    data = {}
    for rep, variant in trial.run_order(candidate, count):
        path = directory/f"{rep:02}-{variant}.jsonl"
        raw = path.read_bytes()
        require(sha256(raw).hexdigest() == meta["records"][path.name], "changed loop trace")
        data[rep, variant] = [decode(line) for line in raw.splitlines()]
    left, right = schedule.variants(candidate)
    for i, (pattern, words) in enumerate(controls.CASES):
        a, b = data[0, left][i], data[0, right][i]
        require((a["value"], a["reps"]) == (b["value"], b["reps"]), "different loop work")
        common = dict(labels, left=left, right=right, pattern=pattern, words=words,
                      reps=a["reps"], value=a["value"])
        samples = []
        for rep in range(count):
            x, y = (data[rep, variant][i]["elapsed_ns"] for variant in (left, right))
            ns, other = x/a["reps"], y/b["reps"]
            samples.append(dict(common, pair=rep+1, first="right" if rep % 2 else "left",
                                left_elapsed_ns=x, right_elapsed_ns=y, left_ns=ns, right_ns=other,
                                speed=ns/other))
        summary = dict(common)
        for field in ("left_ns", "right_ns", "speed"):
            values = [r[field] for r in samples]
            summary[field] = median(values)
            interval = stats.interval(values, count) if count == 12 else {}
            for bound in ("low", "high"):
                summary[field+"_"+bound] = interval.get(bound)
        # Each repetition's untimed diagnostic already matched the same independent model.
        for side, trace in (("left", a), ("right", b)):
            summary.update({side+"_"+k: trace[k] for k in COUNTERS})
        tables["loop-pairs"].extend(samples)
        tables["loops"].append(summary)


def probe_tables(root, directory, labels, tables):
    _, driver = probe_driver(labels["policy"])
    left, right = schedule.variants(labels["comparison"])
    meta = unseal(decode((directory/"complete.json").read_bytes()))
    require((meta["left"], meta["right"], meta["pairs"]) == (left, right, labels["pairs"])
            and meta["binding"].get("policy", "loops") == run.model_policy(labels["policy"]),
            "wrong probe comparison")
    for row in driver.verify(root, directory):
        values = dict(row)
        values["speed_low"] = values.pop("speed_lo", None)
        values["speed_high"] = values.pop("speed_hi", None)
        tables["patterns"].append(dict(labels, **values))
    for name, source in (("pattern-pairs", "pairs"), ("diagnostics", "diagnostics")):
        tables[name].extend(dict(labels, left=left, right=right, **row) if name == "diagnostics"
                            else dict(labels, **row) for row in rows(directory/(source+".csv")))


def text_bytes(executable):
    output = subprocess.check_output(["size", "-A", str(executable)], text=True)
    sizes = [int(line.split()[1]) for line in output.splitlines() if line.startswith(".text ")]
    require(len(sizes) == 1 and sizes[0] > 0, "missing or duplicate .text section")
    return sizes[0]


def builds(root, policy, source):
    probe, driver = probe_driver(policy)
    module = patterns if policy == "loops" else driver.driver(run.model_policy(policy))
    module.binding(root, run.BUILD_CPUS)
    for variant in run.BUILD_CPUS:
        directory = root/"bin"/variant
        meta = directory/"build.json"
        artifacts = build.artifacts_for(root, variant, source, complete=True)
        record = unseal(decode(meta.read_bytes()))
        require(record["coverage"]["binary_sha256"] == artifacts["stm-bench"], "wrong STAMP audit")
        exe = driver.executable(root, variant)
        probe_meta = exe.with_suffix(".json")
        for name, path in [*((p, directory/p) for p in build.PROGRAMS), (probe, exe)]:
            yield dict(policy=policy, variant=variant, program=name,
                       features=",".join(record["features"]), text_bytes=text_bytes(path),
                       sha256=file_hash(path), build_sha256=file_hash(meta),
                       probe_sha256=file_hash(probe_meta) if name == probe else None)


def synthetic(root, policy, tables, receipts):
    probe, _ = probe_driver(policy)
    for phase, prefix, n in PHASES:
        for family, collect in (("loops", loop_tables), (probe, probe_tables)):
            parent = root/(prefix+family)
            require(parent.is_dir() and {p.name for p in parent.iterdir()} == set(COMPARISONS),
                    f"incomplete synthetic comparisons in {parent}")
            for comparison in COMPARISONS:
                directory = parent/comparison
                path = directory/"complete.json"
                receipts[str(path.relative_to(root))] = file_hash(path)
                labels = dict(policy=policy, phase=phase, comparison=comparison, pairs=n)
                collect(root, directory, labels, tables)


def provenance(root, policy):
    # The checkout enclosing the build can be newer than the source baseline.
    prepare.verify(Path.cwd(), policy)
    source = unseal(decode((root/"source.json").read_bytes()))
    origin = dict(source["origin"])
    require(origin.pop("sources") == build.shared.sources(), "wrong source tree for this release")
    scripts = ["run.py", "report.py", "evidence.py", "prepare.py", "patterns.py", "patterns.rs"]
    if policy != "loops":
        scripts.extend(["challenge.py", "challenge.rs"])
    if run.model_policy(policy) == "bounded":
        scripts.extend(["bounded.py", "bounded.md"])
    if policy == "contiguous":
        scripts.extend(["contiguous.py", "contiguous.md"])
    return dict(run=root.name, policy=policy, base_revision=prepare.REV, origin=origin,
                source=file_hash(root/"source.json"), archive=source["archive"],
                preflight=file_hash(root/"preflight.json"), protocol=file_hash(HERE/"protocol.md"),
                followup=file_hash(HERE/"followup.md") if policy != "loops" else None,
                patches={name: file_hash(HERE/name) for name in prepare.PATCHES[policy]},
                drivers={name: file_hash(HERE/name) for name in scripts})


def export(root, out, policy, blocks=None):
    root, out = Path(root).resolve(), Path(out).resolve()
    require(not out.exists() and policy in prepare.PATCHES, "need a new output directory and known policy")
    require(Path(trial.__file__).resolve().is_relative_to(Path.cwd().resolve()),
            "run from the isolated tree with that tree on PYTHONPATH")
    runner.MEASUREMENT_LOCK = root.parent/"applications/.measurement.lock"
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp)/"tables"
        receipts = {}
        blocks = [(root/p).resolve() for p in blocks] if blocks else sorted(p.parent for p in root.rglob("options.gz"))
        for block in blocks:
            path = block/"complete.gz"
            receipts[str(path.relative_to(root))] = file_hash(path)
        # report.export takes the application lock and checks the quick receipts.
        if blocks:
            report.export(root, stage, blocks)
        with runner.measurement_lock():
            run.check_preflight(root)
            meta = provenance(root, policy)
            tables = defaultdict(list)
            tables["builds"] = list(builds(root, policy, meta["source"]))
            synthetic(root, policy, tables, receipts)
            for name, data in tables.items():
                control.write(stage/(name+".csv"), data)
            require(all(file_hash(root/path) == value for path, value in receipts.items()),
                    "receipt changed during export")
            hashes = {p.name: file_hash(p) for p in sorted(stage.glob("*.csv"))}
            save(stage/"provenance.json", seal(dict(meta, receipts=receipts, tables=hashes)))
            require(not out.exists(), "output directory already exists")
            stage.rename(out)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--policy", choices=prepare.PATCHES, required=True)
    parser.add_argument("--block", type=Path, action="append",
                        help="quick block relative to ROOT, repeatable (default: discover all)")
    args = parser.parse_args()
    export(args.root, args.out, args.policy, args.block)
