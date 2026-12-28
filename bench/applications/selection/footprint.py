"""Record or replay separate GDB stack probes from the contiguous release."""
import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from bench.applications.optimization import control, paired, resources
from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.reread import build, controls
from bench.applications.runner import save
from bench.stamp import runner

if __package__:
    from . import prepare, run
else:
    import prepare, run

VARIANTS = tuple(run.BUILD_CPUS)
FILLS = (0xA5, 0x5A)
PATTERNS = ("single", "twice", "gather", "early")


class Trial:
    """Route the resource helper's bin and resources paths to separate locations."""

    def __init__(self, root, name):
        require(name and name == Path(name).name and name != "..", "invalid trial name")
        self.root = root
        self.directory = root/"footprint"/name
        self.environment = self.directory/"environment.json"
        self.reference = root/"loops/static/environment.json"

    def __truediv__(self, key):
        return (self.root if key == "bin" else self.directory)/key


def binaries(trial, variants):
    require(variants == VARIANTS, "wrong resource variants")
    source = file_hash(trial.root/"source.json")
    return {v: build.artifacts_for(trial.root, v, source, complete=True) for v in variants}


def identity(trial):
    files = {"source": trial.root/"source.json", "preflight": trial.root/"preflight.json",
             "reference": trial.reference, "script": resources.SCRIPT, "resources": resources.__file__,
             "controls": controls.__file__, "options": paired.__file__, "footprint": __file__}
    return dict(policy="contiguous", run=trial.root.name, trial=trial.directory.name,
                base_revision=prepare.REV, inputs={k: file_hash(v) for k, v in files.items()},
                patches={p: file_hash(prepare.HERE/p) for p in prepare.PATCHES["contiguous"]},
                builds={v: file_hash(trial/"bin"/v/"build.json") for v in VARIANTS})


def measure(trial):
    require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
    before = identity(trial)
    trial.directory.mkdir(parents=True)
    with controls.window(trial.environment, controls.snapshot(trial.reference)):
        resources.run(trial, runner.PASS_FDS[0], variants=VARIANTS, binaries=binaries, generated=True)
    require(before == identity(trial), "resource inputs changed")
    save(trial/"complete.json", seal(dict(**before, environment=file_hash(trial.environment),
                                         manifest=file_hash(trial/"resources/manifest.json"))))


def generated(trial, meta):
    baseline = {}
    for variant in VARIANTS:
        logs = [resources.watermarks(trial/"resources"/f"loops-{variant}-{fill}.log", meta) for fill in FILLS]
        for pattern, row, other in zip(PATTERNS, *logs, strict=True):
            a, b = row.pop("touched_bytes"), other.pop("touched_bytes")
            require(row == other and row["pattern"] == pattern and 0 < min(a, b) <= max(a, b) < 508*1024,
                    "inconsistent generated stack measurements")
            paired.check_options(row, variant)
            # Unlike the timed early-break control, this probe stops at the last word.
            expected = 511*512//2 if pattern == "early" else controls.model(pattern, 1024, variant)["value"]
            require((row["capacity"], row["writes"], row["value"]) == (1024, 0, expected),
                    "different generated probe")
            row.update(touched_bytes=max(a, b), fill_a5=a, fill_5a=b)
            base = baseline.setdefault(pattern, row)
            yield dict(variant=variant, **row,
                       **{k+"_ratio": row[k]/base[k] for k in ("touched_bytes", "store_bytes", "scratch_bytes")})


def export(trial, out):
    require(not out.exists(), "output directory already exists")
    receipt = unseal(decode((trial/"complete.json").read_bytes()))
    directory = trial/"resources"
    require(receipt == dict(**identity(trial), environment=file_hash(trial.environment),
                            manifest=file_hash(directory/"manifest.json")), "changed footprint inputs")
    require(controls.snapshot(trial.environment) == controls.snapshot(trial.reference), "different HX90 settings")
    meta = unseal(decode((directory/"manifest.json").read_bytes()))
    logs = {f"{prefix}{v}-{fill}.log" for v in VARIANTS for fill in FILLS for prefix in ("", "loops-")}
    require(meta["traces"].keys() == logs and {p.name for p in directory.iterdir()} == logs | {"manifest.json"},
            "missing or extra GDB logs")
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp)/"tables"
        probes, _ = resources.report(trial, stage, variants=VARIANTS, binaries=binaries)
        loops = list(generated(trial, meta))
        for row in probes + loops:
            fields = ("store_bytes", "scratch_bytes", "fill_a5", "fill_5a",
                      "lane_bytes" if "pattern" in row else "tx_bytes")
            require(all(type(row[k]) is int and row[k] > 0 for k in fields), "invalid resource sizes")
        control.write(stage/"generated.csv", loops)
        hashes = {p.name: file_hash(p) for p in sorted(stage.glob("*.csv"))}
        save(stage/"provenance.json", seal(dict(**receipt, tables=hashes, binaries=meta["binaries"],
                                               traces=meta["traces"])))
        require(not out.exists(), "output directory already exists")
        stage.rename(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--trial", default="default", help="new subdirectory name under ROOT/footprint")
    commands = parser.add_mutually_exclusive_group(required=True)
    commands.add_argument("--run", action="store_true")
    commands.add_argument("--out", type=Path)
    args = parser.parse_args(argv)
    trial = Trial(args.root.resolve(), args.trial)
    runner.MEASUREMENT_LOCK = trial.root.parent/"applications/.measurement.lock"
    with runner.measurement_lock():
        prepare.verify(Path.cwd(), "contiguous")
        run.check_preflight(trial.root)
        origin = unseal(decode((trial.root/"source.json").read_bytes()))["origin"]
        require(origin["sources"] == build.shared.sources(), "wrong contiguous release")
        if args.run:
            measure(trial)
        else:
            export(trial, args.out.resolve())


if __name__ == "__main__":
    main()
