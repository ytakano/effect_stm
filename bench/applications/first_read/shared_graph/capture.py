"""Collect reproducible, untimed SGR1 worker streams from pinned C STAMP."""
import argparse
import gzip
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile

from ...selection.graph import capture as original

HERE = Path(__file__).resolve().parent
REFERENCE = original.HERE / "data/manifest.json"
BASE = json.loads(REFERENCE.read_text())
CASES = original.CASES
WORKERS = (1, 3, 5, 7)
# TM_BEGIN line numbers, grouped by thread_start in the pinned source.
SITES = {
    "bayes": ({386, 481}, {1189, 1202, 1267, 1288, 1296, 1317, 1326, 1348,
                           1385, 1414, 1425, 1437, 1451}),
    "yada": ({207, 215, 228, 233, 246, 254},),
}
WRITE = 1 << 31


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def arguments(case, workers):
    return [*CASES[case].split()[:-1], f"-t{workers}"]


def sources():
    paths = {f: HERE / f for f in ("trace.h", "trace.c", "capture.py")}
    paths.update({"selection/graph/capture.py": original.HERE / "capture.py",
                  "selection/graph/data/manifest.json": REFERENCE})
    return {name: original.digest(path) for name, path in paths.items()}


def flags(app):
    # Use exactly the sources and flags of the published single-worker run.
    return [*BASE["build"][app]["flags_and_sources"], "-include", "tm.h",
            "-include", "../trace.h", "../trace.c", "-Wl,--wrap=free", "-lm"]


def build(folder):
    args = flags(folder.name)
    subprocess.run(["gcc", f"-ffile-prefix-map={folder.parent}=.", *args, "-o", "traced"],
                   cwd=folder, check=True, timeout=300)
    return dict(flags_and_sources=args, traced=original.digest(folder / "traced"))


def inspect(path, case, workers):
    """Check SGR1 and measure peak per-transaction SS-STM log requirements.

    reads counts every read operation. max_reads counts distinct slots read
    before their first buffered write, including slots never written.
    A later write preserves the earlier read-log entry.
    """
    sites = SITES[case.split("-")[0]]
    data = path.read_bytes()
    require(len(data) >= 20 and data[:4] == b"SGR1", "bad SGR1 header")
    n, phases, slots, transactions = struct.unpack_from("<4I", data, 4)
    require(n == workers and n in WORKERS and phases == len(sites)
            and 0 < slots <= len(data) // 4 and transactions, "bad dimensions")
    by_phase = [[0] * workers for _ in sites]
    touched = bytearray(slots)  # bits 0..6: workers, bit 7: at least one write
    pos = 20
    reads = writes = max_ops = max_reads = max_writes = distinct = 0
    previous = -1
    for _ in range(transactions):
        require(pos + 16 <= len(data), "truncated transaction")
        phase, worker, site, count = struct.unpack_from("<4I", data, pos)
        pos += 16
        require(previous <= phase <= previous + 1 and phase < phases and worker < workers
                and site in sites[phase] and pos + 4 * count <= len(data), "bad transaction")
        if phase != previous:
            live = list(range(workers))
            previous = phase
        # Missing turns mean an exit. A retired worker must never return.
        while live and live[0] != worker:
            live.pop(0)
        require(live, "unexpected worker order")
        live.append(live.pop(0))
        by_phase[phase][worker] += 1
        rset, wset = set(), set()
        for op in struct.unpack_from(f"<{count}I", data, pos):
            slot = op & (WRITE - 1)
            require(slot < slots and slot <= distinct, "invalid field id")
            if slot == distinct:
                distinct += 1
            touched[slot] |= 1 << worker
            if op & WRITE:
                touched[slot] |= 128
                writes += 1
                wset.add(slot)
            else:
                reads += 1
                if slot not in wset:
                    rset.add(slot)
        pos += 4 * count
        max_reads = max(max_reads, len(rset))
        max_writes = max(max_writes, len(wset))
        max_ops = max(max_ops, count)
    require(pos == len(data) and distinct == slots and all(map(all, by_phase)),
            "incomplete worker traces or trailing bytes")
    shared = [mask for mask in touched if (mask & 127).bit_count() > 1]
    return dict(workers=workers, phases=phases, slots=slots, transactions=transactions,
                by_phase=by_phase, reads=reads, writes=writes, max_ops=max_ops,
                max_reads=max_reads, max_writes=max_writes, shared_slots=len(shared),
                shared_written_slots=sum(mask >> 7 for mask in shared))


def check_summary(case, workers, output):
    expected = BASE["cases"][case]["output"]
    app = case.split("-")[0]
    original.checked_output(app, "\n".join(output))
    # Parallel work distribution can change the learned score or mesh.
    skip = {-2} if app == "bayes" else {-3, -2}
    require(len(output) == len(expected) and all(
        line == expected[i] or workers > 1 and i - len(output) in skip
        for i, line in enumerate(output)), "unexpected STAMP summary")


def check_manifest(manifest):
    require(manifest["revision"] == original.REVISION == BASE["revision"]
            and manifest["driver"] == sources() and manifest["compiler"]
            and manifest["cases"], "wrong capture provenance")
    apps = set()
    for name, row in manifest["cases"].items():
        case = name.rsplit("-w", 1)[0]
        n = row["workers"]
        require(case in CASES and n in WORKERS and name == f"{case}-w{n}", "bad case")
        app = case.split("-")[0]
        apps.add(app)
        ref = BASE["cases"][case]
        require(row["args"] == arguments(case, n) and row["inputs"] == ref["inputs"]
                and row["complete"] is True and re.fullmatch("[0-9a-f]{64}", row["sha256"])
                and row["repeat_sha256"] == row["sha256"], "wrong capture metadata")
        check_summary(case, n, row["output"])
        phases = row["by_phase"]
        require(row["phases"] == len(phases) == len(SITES[app])
                and all(len(p) == n and all(type(t) is int and t > 0 for t in p) for p in phases)
                and row["transactions"] == sum(map(sum, phases)), "wrong phase counts")
        if n == 1:
            require(all(row[k] == ref[k] for k in ("reads", "writes", "transactions")),
                    "single-worker totals disagree with the published trace")
        require(0 < row["max_reads"] <= min(row["slots"], row["reads"], row["max_ops"])
                and 0 < row["max_writes"] <= min(row["slots"], row["writes"], row["max_ops"])
                and row["max_ops"] <= row["reads"] + row["writes"]
                and 0 <= row["shared_written_slots"] <= row["shared_slots"] <= row["slots"]
                and (row["shared_written_slots"] > 0 if n > 1 else row["shared_slots"] == 0),
                "bad field counts")
    require(set(manifest["build"]) == apps and all(
        b["flags_and_sources"] == flags(app) and re.fullmatch("[0-9a-f]{64}", b["traced"])
        for app, b in manifest["build"].items()), "wrong build metadata")


def capture(folder, case, workers, path):
    args = arguments(case, workers)
    inputs = {}
    for name, expected in BASE["cases"][case]["inputs"].items():
        source = folder / name
        source.write_bytes(gzip.decompress((folder / (name + ".gz")).read_bytes()))
        inputs[name] = original.digest(source)
        require(inputs[name] == expected, "unexpected Yada input")
    results = []
    for i in range(2):
        run = subprocess.run(["./traced", *args], cwd=folder, check=True, text=True,
                             capture_output=True, timeout=300)
        output = original.checked_output(folder.name, run.stdout)
        check_summary(case, workers, output)
        trace = folder / "trace.bin"
        results.append((output, original.digest(trace)))
        trace.rename(path if i == 0 else folder / "repeat.bin")
    require(results[0] == results[1], f"unstable capture: {path.stem}")
    return dict(args=args, inputs=inputs, output=output, complete=True,
                sha256=results[0][1], repeat_sha256=results[1][1],
                **inspect(path, case, workers))


def main(repo, out, workers=WORKERS, cases=tuple(CASES)):
    out.mkdir(parents=True)
    with tempfile.TemporaryDirectory(dir=out.resolve()) as directory:
        root = Path(directory)
        original.extract(repo, root)
        for name in ("trace.h", "trace.c"):
            shutil.copyfile(HERE / name, root / name)
        builds = {}
        records = {}
        for case in cases:
            app = case.split("-")[0]
            if app not in builds:
                builds[app] = build(root / app)
            for n in workers:
                name = f"{case}-w{n}"
                print(name, flush=True)
                records[name] = capture(root / app, case, n, out / (name + ".bin"))
    compiler = subprocess.check_output(["gcc", "--version"], text=True).splitlines()[0]
    manifest = dict(revision=original.REVISION, build=builds, cases=records,
                    compiler=compiler, driver=sources())
    check_manifest(manifest)
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path, help="local STAMP git repository")
    parser.add_argument("out", type=Path, help="new output directory")
    parser.add_argument("--workers", nargs="+", type=int, choices=WORKERS, default=WORKERS)
    parser.add_argument("--cases", nargs="+", choices=CASES, default=tuple(CASES))
    args = parser.parse_args()
    main(args.repo, args.out, args.workers, args.cases)
