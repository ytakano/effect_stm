"""Run from the bounded or contiguous source tree with the three release directories in policy order."""
import argparse
from collections import defaultdict
from pathlib import Path
from tempfile import TemporaryDirectory

from bench.applications.optimization import build, control
from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.reread.screen_results import rows
from bench.applications.runner import save
from bench.stamp import runner

if __package__:
    from . import evidence, mixed, prefix, prepare, run
else:
    import evidence, mixed, prefix, prepare, run

HERE = Path(__file__).resolve().parent
PLANS = {
    "prefix": {"straight-guarded": ("straight", "guarded"), "guarded-bounded": ("guarded", "bounded"),
               "straight-bounded": ("straight", "bounded")},
    "mixed": {"static": ("ordered", "static"), "adaptive": ("ordered", "adaptive"),
              "static-adaptive": ("static", "adaptive")},
}


def check(roots, policies, implementation):
    # Both releases emit "bounded" in prefix traces. Match the actual release
    # to the selected patch set before writing anything below the third root.
    prepare.verify(Path.cwd(), implementation)
    source = unseal(decode((roots["bounded"]/"source.json").read_bytes()))
    require(source["origin"]["sources"] == build.sources(), f"wrong release for {implementation}")
    for policy in policies:
        root = roots[policy]
        run.check_preflight(root)
        require(prefix.recorded(root, "adaptive") == policy, f"wrong release for {policy}")


def collect(roots, family, comparison, repeat, implementation="bounded"):
    plan = PLANS[family]
    names = [comparison] if comparison else list(plan)
    base = roots["bounded"]/(("repeat-" if repeat else "")+family)
    require(all(not (base/name).exists() for name in names), "measurement already exists")
    check(roots, [p for p in prefix.POLICIES if any(p in plan[n] for n in names)]
          if family == "prefix" else ("bounded",), implementation)
    count = 12 if repeat else 6
    for name in names:
        left, right = plan[name]
        print(base/name, count, "pairs", flush=True)
        if family == "prefix":
            prefix.collect(roots[left], roots[right], base/name, "adaptive", count)
        else:
            mixed.collect(roots["bounded"], base/name, left, right, count)


def block(roots, family, directory, phase, count, tables, receipts):
    left, right = PLANS[family][directory.name]
    receipt = directory/"complete.json"
    receipts[str(receipt.relative_to(roots["bounded"]))] = file_hash(receipt)
    meta = unseal(decode(receipt.read_bytes()))
    require((meta["left"], meta["right"], meta["pairs"]) == (left, right, count),
            f"wrong sides or phase in {directory}")
    labels = dict(comparison=directory.name, phase=phase, pairs=count, left=left, right=right)
    if family == "prefix":
        require(meta["binding"]["variant"] == "adaptive", "wrong prefix feature")
        labels.update(left_policy=left, right_policy=right, left_variant="adaptive", right_variant="adaptive")
        summary = prefix.verify(roots[left], roots[right], directory)
        for row in rows(directory/"diagnostics.csv"):
            policy = row.pop("variant")
            tables["prefix-diagnostics"].append(dict(labels, side="left" if policy == left else "right",
                                                     policy=policy, variant="adaptive", **row))
    else:
        labels.update(left_policy="bounded", right_policy="bounded", left_variant=left, right_variant=right)
        summary = mixed.verify(roots["bounded"], directory)
    for row in summary:
        entry = dict(labels, **row)
        entry["speed_low"] = entry.pop("speed_lo", None)
        entry["speed_high"] = entry.pop("speed_hi", None)
        tables[family].append(entry)
    tables[family+"-pairs"].extend(dict(labels, **row) for row in rows(directory/"pairs.csv"))


def builds(roots):
    for family, module in (("prefix", prefix), ("mixed", mixed)):
        for policy in (prefix.POLICIES if module is prefix else ("bounded",)):
            root = roots[policy]
            for variant in (("adaptive",) if module is prefix else mixed.base.VARIANTS):
                exe = module.executable(root, variant)
                yield dict(probe=family, policy=policy, variant=variant, run=root.name,
                           source_sha256=file_hash(root/"source.json"),
                           preflight_sha256=file_hash(root/"preflight.json"),
                           build_sha256=file_hash(root/"bin"/variant/"build.json"),
                           probe_sha256=file_hash(exe.with_suffix(".json")), sha256=file_hash(exe),
                           text_bytes=evidence.text_bytes(exe))


def export(roots, out, implementation="bounded"):
    require(not out.exists(), "output directory already exists")
    check(roots, prefix.POLICIES, implementation)
    tables, receipts = defaultdict(list), {}
    for phase, folder, count in evidence.PHASES:
        for family, plan in PLANS.items():
            base = roots["bounded"]/(folder+family)
            require(base.is_dir() and {p.name for p in base.iterdir()} == plan.keys(),
                    f"incomplete or unexpected comparisons in {base}")
            for name in plan:
                block(roots, family, base/name, phase, count, tables, receipts)
    tables["builds"] = list(builds(roots))
    drivers = ("extra.py", "run.py", "evidence.py", "patterns.py", "challenge.py", "prefix.py",
               "prefix.rs", "mixed.py", "mixed.rs", "protocol.md", "followup.md", "bounded.md", "mixed.md")
    implementations = dict(straight="straight", guarded="guarded", bounded=implementation)
    if implementation == "contiguous":
        drivers += ("contiguous.md",)
        for name, data in tables.items():
            for row in data:
                if name == "builds":
                    row["implementation"] = implementations[row["policy"]]
                else:
                    for side in ("left", "right"):
                        row[side+"_implementation"] = implementations[row[side+"_policy"]]
    out.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=out.parent) as tmp:
        stage = Path(tmp)/"tables"
        for name, data in tables.items():
            control.write(stage/(name+".csv"), data)
        require(all(file_hash(roots["bounded"]/path) == value for path, value in receipts.items()),
                "receipt changed during export")
        meta = dict(receipts=receipts, runs={k: root.name for k, root in roots.items()},
                    implementations=implementations, base_revision=prepare.REV,
                    patches={name: file_hash(HERE/name) for name in prepare.PATCHES[implementation]},
                    drivers={name: file_hash(HERE/name) for name in drivers},
                    tables={p.name: file_hash(p) for p in sorted(stage.glob("*.csv"))})
        save(stage/"provenance.json", seal(meta))
        require(not out.exists(), "output directory already exists")
        stage.rename(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("roots", nargs=3, type=Path, metavar="ROOT")
    parser.add_argument("--policy", choices=("bounded", "contiguous"), default="bounded",
                        help="implementation in the third release and current working directory")
    commands = parser.add_subparsers(dest="command", required=True)
    for family, plan in PLANS.items():
        cmd = commands.add_parser(family)
        cmd.add_argument("comparison", nargs="?", choices=plan)
        cmd.add_argument("--repeat", action="store_true", help="use 12 fresh pairs instead of six")
    commands.add_parser("export").add_argument("out", type=Path)
    args = parser.parse_args(argv)
    roots = dict(zip(prefix.POLICIES, (p.resolve() for p in args.roots), strict=True))
    require(len(set(roots.values())) == len(roots), "different release directories required")
    runner.MEASUREMENT_LOCK = roots["bounded"].parent/"applications/.measurement.lock"
    with runner.measurement_lock():
        if args.command == "export":
            export(roots, args.out.resolve(), args.policy)
        else:
            collect(roots, args.command, args.comparison, args.repeat, args.policy)


if __name__ == "__main__":
    main()
