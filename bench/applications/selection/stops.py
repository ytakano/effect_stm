"""Compare the existing indirect scan across three builds of the contiguous source."""
import argparse
from collections import defaultdict
from pathlib import Path
from tempfile import TemporaryDirectory

from bench.applications.optimization import build as shared, control
from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.reread.screen_results import rows
from bench.applications.runner import save
from bench.stamp import runner

if __package__:
    from . import evidence, prefix, prepare, run
else:
    import evidence, prefix, prepare, run

HERE = Path(__file__).resolve().parent
PLANS = {"static": ("ordered", "static"), "adaptive": ("ordered", "adaptive"),
         "static-adaptive": ("static", "adaptive")}


def binding(root, sides):
    return dict(**prefix.single("bounded").binding(root, sides), implementation="contiguous",
                helper=file_hash(prefix.challenge.__file__), prefix=file_hash(prefix.__file__),
                stops=file_hash(__file__))


def driver():
    module = prefix.single("bounded")
    module.CASES = prefix.CASES
    module.COUNTS = (*prefix.COUNTS, "checksum")
    module.expected = lambda case, side, diag: prefix.expected(case, "bounded", side, diag)
    module.binding = binding
    return module


def build(root):
    # The cross-release experiment already measured this exact adaptive executable.
    binding(root, ("adaptive",))
    for variant in run.BUILD_CPUS:
        if variant != "adaptive":
            prefix.build(root, variant, "bounded")
        rows = prefix.diagnose(root, variant)
        require(len(rows) == 11, "incomplete prefix diagnostics")
        print(variant, len(rows), "diagnostics passed", flush=True)
    binding(root, run.BUILD_CPUS)


def collect(root, repeat, comparison=None):
    _, folder, pairs = evidence.PHASES[int(repeat)]
    base = root/(folder+"stops")
    names = [comparison] if comparison else list(PLANS)
    require(all(not (base/name).exists() for name in names), "measurement already exists")
    for name in names:
        print(base/name, pairs, "pairs", flush=True)
        driver().collect(root, base/name, *PLANS[name], pairs=pairs)


def verify(root, path, pairs):
    meta = unseal(decode((path/"complete.json").read_bytes()))
    require((meta["left"], meta["right"]) == PLANS[path.name] and meta["pairs"] == pairs,
            "different stop comparison or phase")
    return driver().verify(root, path)


def export(root, out):
    require(not out.exists(), "output directory already exists")
    receipts, tables = {}, defaultdict(list)
    for phase, folder, pairs in evidence.PHASES:
        base = root/(folder+"stops")
        require(base.is_dir() and {p.name for p in base.iterdir()} == PLANS.keys(), "incomplete stop comparisons")
        for name, (left, right) in PLANS.items():
            path = base/name
            receipts[str(path.relative_to(root))] = file_hash(path/"complete.json")
            summary = verify(root, path, pairs)
            labels = dict(implementation="contiguous", policy="bounded", phase=phase, comparison=name,
                          pairs=pairs, left=left, right=right)
            for item in summary:
                row = dict(item, **labels)
                row["speed_low"] = row.pop("speed_lo", None)
                row["speed_high"] = row.pop("speed_hi", None)
                tables["patterns"].append(row)
            for item in rows(path/"diagnostics.csv"):
                tables["diagnostics"].append(dict(item, **labels, side="left" if item["variant"] == left else "right"))
            tables["pairs"].extend(dict(item, **labels) for item in rows(path/"pairs.csv"))
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp)/"tables"
        for name, data in tables.items():
            control.write(stage/(name+".csv"), data)
        require(all(file_hash(root/key/"complete.json") == value for key, value in receipts.items()),
                "changed stop receipts")
        files = ("stops.py", "prefix.py", "prefix.rs", "patterns.py", "challenge.py", "bounded.md", "contiguous.md")
        meta = dict(run=root.name, implementation="contiguous", policy="bounded", base_revision=prepare.REV,
                    receipts=receipts, binding=binding(root, run.BUILD_CPUS),
                    binaries={v: file_hash(prefix.executable(root, v)) for v in run.BUILD_CPUS},
                    source=file_hash(root/"source.json"), preflight=file_hash(root/"preflight.json"),
                    drivers={name: file_hash(HERE/name) for name in files},
                    patches={name: file_hash(HERE/name) for name in prepare.PATCHES["contiguous"]},
                    tables={p.name: file_hash(p) for p in sorted(stage.glob("*.csv"))})
        save(stage/"provenance.json", seal(meta))
        require(not out.exists(), "output directory already exists")
        stage.rename(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    actions = parser.add_subparsers(dest="action", required=True)
    actions.add_parser("build")
    cmd = actions.add_parser("collect")
    cmd.add_argument("comparison", nargs="?", choices=PLANS)
    cmd.add_argument("--repeat", action="store_true")
    actions.add_parser("export").add_argument("out", type=Path)
    args = parser.parse_args(argv)
    root = args.root.resolve()
    runner.MEASUREMENT_LOCK = root.parent/"applications/.measurement.lock"
    with runner.measurement_lock():
        prepare.verify(Path.cwd(), "contiguous")
        run.check_preflight(root)
        origin = unseal(decode((root/"source.json").read_bytes()))["origin"]
        require(origin["sources"] == shared.sources(), "different contiguous source")
        if args.action == "build":
            build(root)
        elif args.action == "collect":
            collect(root, args.repeat, args.comparison)
        else:
            export(root, args.out.resolve())


if __name__ == "__main__":
    main()
