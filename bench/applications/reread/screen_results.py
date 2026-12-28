"""Recheck matched pairs and publish the development results separately."""
import argparse
from collections import defaultdict
import csv
from datetime import datetime
from pathlib import Path
import shutil
from statistics import median
import subprocess
from tempfile import TemporaryDirectory

from bench.stamp import runner
from ..optimization import aggregate, control, stats
from ..records import decode, encode, file_hash, require, seal, unseal
from . import build, controls, quick, trial

TABLES = ("runs", "pairs", "medians", "reserve", "loops")
PROTOTYPES = dict(compact="position", ordered="position", deferred="prefetch")


def rows(path):
    with path.open(newline="") as stream:
        return list(csv.DictReader(stream))


def summarize(records):
    groups = defaultdict(list)
    for record in records:
        ident = {k: record[k] for k in ("id", "candidate", "stage", "stamp_ms", *stats.KEY)}
        groups[tuple(ident.items())].append(record)
    for fields, group in groups.items():
        require(len(group) in quick.PAIRS and all(int(r["pair"]) == i+1 and r["first"] ==
                ("right" if i % 2 else "left") for i, r in enumerate(group)), "unbalanced screening data")
        result = dict(fields, pairs=len(group))
        for name in quick.METRICS:
            values = [float(r[name]) for r in group]
            result.update({name: median(values), name+"_min": min(values), name+"_max": max(values)})
        yield result


def verify_source(root, release, patch, *, parent=None):
    """Check a reviewed source diff in a fresh directory without loading any code from it."""
    require(patch.read_bytes() == release.with_suffix(".patch").read_bytes(), "different experiment patch")
    base = unseal(decode((root/"source.json").read_bytes()))["origin"]["sources"]
    variant = unseal(decode((release/"source.json").read_bytes()))["origin"]["sources"]
    patches = [patch] if parent is None else [parent, patch]
    paths = {line[6:] for p in patches for line in p.read_text().splitlines() if line.startswith("+++ b/")}
    require(paths and base.keys() == variant.keys() and
            {k for k in base if base[k] != variant[k]} <= paths, "unexplained release source difference")
    model = build.HERE/"controls.py"
    with TemporaryDirectory() as tmp:
        for name in paths:
            path = Path(name)
            require(not path.is_absolute() and ".." not in path.parts and path.parts[0] in ("crates", "bench"),
                    "unexpected patch path")
            if name in base:
                require(file_hash(path) == base[name], "use the original read experiment sources")
            (tmp/path).parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(path, tmp/path)
        for p in patches:
            subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"],
                           input=p.read_bytes(), cwd=tmp, check=True)
        for name in paths & variant.keys():
            require(file_hash(Path(tmp)/name) == variant[name], "release differs from source diff")
        return file_hash(Path(tmp)/model if str(model) in paths else controls.__file__)


def export(root, out):
    out.mkdir(parents=True)
    tables = {key: [] for key in TABLES}
    settings = controls.settings(root)
    windows = []
    checked = set()
    for path in sorted([*root.glob("quick/*/complete.gz"), *root.glob("dev/*/quick/*/complete.gz")]):
        directory = path.parent
        release = directory.parent.parent
        quick.process(release, directory)
        opts = runner.read(directory/"options.gz")
        case, stage = opts["comparison"], opts["stage"]
        original = release == root
        name = case if original else release.name
        require(original or name in PROTOTYPES and case in ("aa", PROTOTYPES[name]), "wrong prototype feature")
        require(quick.stamp.fixed(runner.read(directory/"before.gz")) == settings,
                "different development environment")
        if not original and name not in checked:
            model = verify_source(root, release, build.HERE/"supplement"/(name+".patch"))
            trial.verify(release, release/"micro", archived_model=model)
            require(controls.snapshot(release/"micro/environment.json") == settings,
                    "different control environment")
            for row in rows(release/"micro/loops.csv"):
                require(row["variant"] == PROTOTYPES[name], "different synthetic candidate")
                tables["loops"].append(dict(candidate=name, **row))
            checked.add(name)
        tag = str(directory.relative_to(root))
        label = name+"-aa" if not original and case == "aa" else name
        common = dict(id=tag, candidate=label, stage=stage,
                      stamp_ms=0 if stage == "short" else 2000 if opts["long"] else 150)
        bin_info = {}
        for side, variant in quick.paired.order(case, False):
            record = unseal(decode((release/"bin"/variant/"build.json").read_bytes()))
            bin_info[side+"_stamp"] = record["artifacts"]["stm-bench"]
            bin_info[side+"_short"] = record["artifacts"]["ss_search"]
        start, end = (datetime.fromisoformat(runner.read(directory/(p+".gz"))["utc"]) for p in ("before", "after"))
        require(start < end, "invalid development window")
        windows.append((start, end))
        tables["runs"].append(dict(**common, comparison=case, pairs=opts["pairs"], start_utc=start.isoformat(),
                                   seconds=(end-start).total_seconds(), receipt=file_hash(path),
                                   source=file_hash(release/"source.json"),
                                   patch="" if original else file_hash(release.with_suffix(".patch")), **bin_info))
        for row in rows(directory/"pairs.csv"):
            require(row.pop("comparison") == case and row.pop("stage") == stage, "wrong release")
            tables["pairs"].append(dict(**common, **row))
        if stage == "main":
            diag = {side: {"ss": runner.read(directory/f"reserve-{side}.gz")[0]["details"]}
                    for side in ("left", "right")}
            for d in aggregate.diagnostics_rows(case, diag):
                tables["reserve"].append(dict(**common, **{k: v for k, v in d.items() if not k[1:].isdecimal()}))
    windows.sort()
    require(all(a[1] <= b[0] for a, b in zip(windows, windows[1:])), "overlapping development windows")
    tables["medians"] = list(summarize(tables["pairs"]))
    hashes = {}
    for table, items in tables.items():
        if items:
            path = out/(table+".csv")
            control.write(path, items)
            hashes[table] = file_hash(path)
    (out/"screen.json").write_text(encode(seal(dict(run=root.name, role="exploratory", tables=hashes)))+"\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    export(args.root, args.out)
