"""Recover a balanced, verified prefix as exploratory evidence only."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from bench.stamp import paired as stamp, schedule
from ..optimization import aggregate, environment, short, stats
from ..records import decode, file_hash, require, seal, unseal, encode
from . import build, controls, experiment

CASE = "position"
STAMP_PAIRS = 12
SHORT_PAIRS = 24
FILES = ("position", "position-reserve")


def checked_prefix(root):
    """Do not alter, complete, repair or include data from an interrupted window."""
    original = root/"stamp"/CASE
    plan = schedule.paired_groups(CASE, 24)
    paths = dict(left=root/"bin/baseline/stm-bench", right=root/"bin"/CASE/"stm-bench")
    manifest = stamp.r.read(original/"manifest.gz")
    expected = stamp.binding(CASE, paths, plan)
    for key in ("run_id", "environment", "hx90"):
        expected[key] = manifest["binding"][key]
    require(manifest["binding"] == expected and manifest["plan"] == plan, "different STAMP manifest")
    stamp.check_failures(original, expected)
    # The verifier rejects extra groups by design. Expose only the first
    # balanced stage; the original run retains every later file unchanged.
    groups = schedule.paired_groups(CASE, STAMP_PAIRS)
    require(groups == plan[:len(groups)], "changed prefix")
    with TemporaryDirectory() as tmp:
        subset = Path(tmp)
        for path in original.iterdir():
            if not path.name.startswith("group-") or int(path.stem.removeprefix("group-")) < len(groups):
                (subset/path.name).symlink_to(path.resolve())
        checked, missing, diag = stamp.inspect(subset, groups, expected, paths)
    require(not missing and diag, "unverified prefix")
    csv = schedule.paired_csv(groups, checked)
    rows, inputs = aggregate.stamp_series(csv, CASE, STAMP_PAIRS)
    require(all(r["input_sha256"] == inputs["labyrinth", 1, 1]
                for side in diag.values() for r in side.values()), "wrong diagnostic input")
    return rows, diag


def replay(root, out):
    source = root/"through-selective/summary.json"
    meta = unseal(decode(source.read_bytes()))
    require(meta["comparisons"] == ["aa", "selective"] and meta["pairs"] == SHORT_PAIRS
            and meta["methods"] == experiment.methods(root) and meta["plan"] == build.verify(root)["plan"],
            "unexpected source comparison")
    settings = controls.settings(root)
    require(short.manifest(root, CASE)[1] == settings, "different environment")
    stamp_rows, diag = checked_prefix(root)
    short_rows, _, _ = aggregate.short_series(root, CASE, SHORT_PAIRS)
    # Verify the RAW timelines of the first 12 blocks and the whole short
    # series. The short replay itself checks all 24 blocks for overlap.
    _, intervals = environment.inspect(root, CASE, STAMP_PAIRS, settings)
    last = root/f"short/{CASE}/short-{SHORT_PAIRS - 1:02d}.jsonl"
    stop = decode(last.read_bytes().splitlines()[-1])["end"]
    require(stop <= min(start for start, _ in intervals[:192*STAMP_PAIRS]), "overlapping trials")
    rows = stamp_rows + short_rows
    stats.check_conditions(rows)
    require(aggregate.usable(next(r for r in rows if stats.primary(r, CASE)), CASE, diag),
            "no position hits")
    out.mkdir(parents=True)
    aggregate.write_rows(out/"position.csv", rows)
    aggregate.write_rows(out/"position-reserve.csv", aggregate.diagnostics_rows(CASE, diag))
    info = dict(run=root.name, role="exploratory", plan=meta["plan"], source=file_hash(source),
                stamp_pairs=STAMP_PAIRS, short_pairs=SHORT_PAIRS,
                tables={name: file_hash(out/(name+".csv")) for name in FILES})
    (out/"position.json").write_text(encode(seal(info))+"\n")
    for r in rows:
        if stats.primary(r, CASE) or r["app"] == "labyrinth" and r["input"] == 0 and r["workers"] == 3:
            print(stats.identity(r), *(r[k+"_median"] for k in stats.metrics(r)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    replay(args.root, args.out)
