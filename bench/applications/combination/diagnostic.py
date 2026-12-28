"""Pin the diagnostic overlay and run or replay the five within-binary comparisons."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

from bench.applications.optimization import control
from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.reread import build, within
from bench.applications.reread.screen_results import rows
from bench.applications.runner import save
from bench.stamp import paired, runner
import export
import prepare

HERE = Path(__file__).resolve().parent
MODES = ("abc", "off", "bc", "ab", "ac")
FILES = ("experiment.patch", "within.patch", "diagnostic.md", "diagnostic.py", "prepare.py")


def verify_source():
    with tempfile.TemporaryDirectory() as tmp:
        expected = Path(tmp)/"within"
        prepare.materialize(expected)
        subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"], cwd=expected,
                       input=(HERE/"within.patch").read_bytes(), check=True)
        files = {Path(p) for p in build.shared.sources()}
        for pattern in ("crates/**/*.rs", "bench/**/*.py"):
            files.update(p.relative_to(expected) for p in expected.glob(pattern))
            files.update(Path().glob(pattern))
        for f in files:
            require((expected/f).read_bytes() == f.read_bytes(), f"different diagnostic source {f}")


def verify(root, *, start=False):
    verify_source()
    origin = unseal(decode((root/"source.json").read_bytes()))["origin"]
    require(origin["sources"] == build.shared.sources(), "wrong diagnostic source")
    binary = root/"bin"/within.VARIANT/"stm-bench"
    info = within.release(root, binary)
    record = dict(modes=list(MODES), release=info, files={f: file_hash(HERE/f) for f in FILES})
    path = root/"diagnostic.json"
    if start:
        require(build.shared.freeze(root) == info["source"], "diagnostic release changed")
        if not path.exists():
            save(path, seal(record))
    require(unseal(decode(path.read_bytes())) == record, "different diagnostic plan or binary")
    return binary, info["identity"]


def preflight(root, collect):
    binary, identity = verify(root, start=collect)
    cases = paired.checks() + paired.diagnostics()
    directory = root/"smoke"
    if collect:
        directory.mkdir()
    serial = {}
    for mode in MODES:
        path = directory/(mode+".gz")
        if collect:
            p = subprocess.run([binary, "stamp", "smoke"], input=runner.packed([0, cases]),
                               env=dict(os.environ, EFFECT_STM_COMBINATION=mode), pass_fds=runner.PASS_FDS,
                               check=True, stdout=subprocess.PIPE, timeout=300)
            runner.seal(path, dict(sha256=file_hash(binary), rows=decode(p.stdout)))
        record = runner.read(path)
        require(record["sha256"] == identity["binary_sha256"], "different smoke binary")
        for row, case in zip(record["rows"], cases, strict=True):
            paired.check_row(row, identity, mode)
            counts = row["counts"]
            require(row["case"] == case and counts["rounds"] == 1, "wrong smoke run")
            if case["app"] == "labyrinth" and case["engine"] == "ss" and case["workers"] == 1:
                key = case["variant"]
                value = (row["details"]["input_sha256"], counts["units"], counts["success"])
                require(serial.setdefault(key, value) == value, "serial routing outcome changed")
        print(mode, len(cases), "checks", flush=True)
    require(serial.keys() == {0, 1}, "missing serial controls")
    return serial


def replay(root, out):
    serial = preflight(root, False)
    pairs, reserve, receipts = [], [], []
    paths = [root/"diagnostic.json"]
    for left in MODES:
        directory = root/"quick"/left
        within.process(root, directory, left)
        pairs.extend(rows(directory/"pairs.csv"))
        reserve.extend(dict(comparison=left, **row) for row in rows(directory/"reserve.csv"))
        paths.extend((root/"smoke"/(left+".gz"), directory/"within.json"))
        receipts.append(directory/"complete.gz")
    require(set((root/"quick").iterdir()) == {p.parent for p in receipts}, "unexpected diagnostic block")
    export.windows(root, receipts)
    out.mkdir(parents=True)
    control.write(out/"pairs.csv", pairs)
    control.write(out/"reserve.csv", reserve)
    control.write(out/"serial.csv", [dict(input=k, input_sha256=v[0], units=v[1], success=v[2])
                                   for k, v in sorted(serial.items())])
    control.write(out/"hashes.csv", [dict(path=str(p.relative_to(root)), sha256=file_hash(p)) for p in paths])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("action", choices=("build", "preflight", "run", "replay"))
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    root = args.root.resolve()
    runner.MEASUREMENT_LOCK = HERE.parents[2]/"results/applications/.measurement.lock"
    if args.action == "build":
        verify_source()
        root.mkdir(parents=True)
        build.release(root, within.VARIANT, "2,4,6,8,10,12,14", build.shared.freeze(root))
    elif args.action == "preflight":
        require(os.sched_getaffinity(0) == set(range(0, 16, 2)), "expected eight physical CPUs")
        with runner.measurement_lock():
            print(preflight(root, True))
    elif args.action == "run":
        preflight(root, False)
        for left in MODES:
            directory = root/"quick"/left
            if directory.exists():
                within.process(root, directory, left)
            else:
                within.run(root, directory, left)
            print("checked", left, "vs abc", flush=True)
    else:
        if not args.out:
            parser.error("replay needs --out")
        replay(root, args.out)


if __name__ == "__main__":
    main()
