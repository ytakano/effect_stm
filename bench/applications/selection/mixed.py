"""Paired fixed-duration mixed scans and updates. Call collect inside measurement_lock()."""
from collections import Counter
import csv
from io import StringIO
import os
from pathlib import Path
from statistics import median
import subprocess

from bench.applications.records import decode, encode, file_hash, require, seal, unseal
from bench.applications.reread import build as releases, controls
from bench.applications.runner import save
from bench.stamp import runner

if __package__:
    from . import challenge
else:
    import challenge

CASES = [(n, p) for n in (8, 64, 256, 6) for p in (1, 7)]
TARGET = 120_000_000
PROBE = Path(__file__).resolve().with_suffix(".rs")
base = challenge.fresh()
base.PROBE = PROBE


def executable(root, variant):
    require(variant in base.VARIANTS, "unknown mixed feature")
    return root/"mixed-bin"/variant


base.executable = executable


def build(root, variant):
    """Build with rustix and the two STM libraries from the selected release."""
    exe = executable(root, variant)
    meta = exe.with_suffix(".json")
    current = base.release(root, variant)
    require(releases.shared.freeze(root) == current["source"], "mixed source mismatch")
    if meta.exists():
        base.binding(root, (variant,))
        return
    exe.parent.mkdir(parents=True, exist_ok=True)
    deps = Path("target")/root.name/variant/"release/deps"
    libs, hashes = [], {}
    for name in ("stm", "stm_backends", "rustix"):
        [lib] = deps.glob(f"lib{name}-*.rlib")
        hashes[str(lib)] = file_hash(lib)
        libs.extend(["--extern", f"{name}={lib}"])
    cmd = ["rustc", "+stable", "--edition", "2024", "-D", "warnings", "-C", "panic=abort",
           "-O", "-L", f"dependency={deps}", *libs, str(PROBE), "-o", str(exe)]
    require(not exe.exists(), "unregistered mixed executable")
    subprocess.run(cmd, check=True, timeout=180)
    require(current == base.release(root, variant) and all(file_hash(k) == v for k, v in hashes.items()),
            "changed mixed inputs")
    save(meta, seal(dict(**current, command=cmd, libraries=hashes, executable=file_hash(exe))))


def binding(root, sides):
    return dict(**base.binding(root, sides), mixed=file_hash(__file__), helper=file_hash(challenge.__file__))


def number(n):
    return type(n) is int and 0 <= n < 2**64


def validate(row, variant, words, workers):
    label = dict(words=words, workers=workers, target_ns=TARGET, ordered=True, position=True,
                 loop_prefetch=variant != "ordered", adaptive=variant == "adaptive",
                 reread=False, selective=False, **{"static": variant != "ordered"})
    require(encode(label) == encode({k: v for k, v in row.items()
                                    if k not in ("values", "elapsed_ns", "reports")}), "wrong mixed case")
    elapsed = row["elapsed_ns"]
    require(number(elapsed) and elapsed >= TARGET and len(row["reports"]) == workers, "bad duration or workers")
    total = Counter()
    flips, ones = [0]*128, [0]*128
    for i, report in enumerate(row["reports"]):
        require(report.keys() == {"cpu", "cycles", "reads", "writes", "flips", "ones", "start_ns", "end_ns"},
                "wrong worker fields")
        cycles, start, end = (report[k] for k in ("cycles", "start_ns", "end_ns"))
        require(number(report["cpu"]) and report["cpu"] == 2*(i+1) and number(cycles) and cycles > 0
                and number(start) and number(end) and start < TARGET <= end <= elapsed, "bad worker run")
        for key, expected in (("reads", 15*cycles), ("writes", cycles)):
            stats = report[key]
            require(stats.keys() == {"success", "limits", "attempts", "conflicts"}
                    and all(map(number, stats.values())), "bad mixed counts")
            success, limits, attempts, conflicts = (stats[k] for k in ("success", "limits", "attempts", "conflicts"))
            require(success+limits == expected and attempts == success+conflicts
                    and 8*limits <= conflicts <= 8*limits + 7*success, "bad mixed retry accounting")
            total[key] += success
            total[key+"_limits"] += limits
            total[key+"_conflicts"] += conflicts
            total["attempts"] += attempts
            total["requests"] += expected
        pairs = words//2
        for j, (a, b) in enumerate(zip(report["flips"], report["ones"], strict=True)):
            require(j < 128 and number(a) and number(b) and b <= a, "bad flip counts")
            scheduled = cycles//pairs + int((j-13*i) % pairs < cycles % pairs) if j < pairs else 0
            require(a <= scheduled, "unscheduled flip")
            flips[j] += a
            ones[j] += b
        require(len(report["flips"]) == 128 and sum(report["flips"]) == report["writes"]["success"],
                "missing flips")
    require(max(r["end_ns"] for r in row["reports"]) == elapsed, "different finish time")
    require(ones == [(f+1)//2 for f in flips], "inconsistent previous values")
    expected = [value for f in flips for value in (1-f%2, f%2)]
    require(encode(row["values"]) == encode(expected), "wrong final cells")
    conflicts = total["reads_conflicts"] + total["writes_conflicts"]
    limits = total["reads_limits"] + total["writes_limits"]
    require(workers != 1 or conflicts == 0, "unexpected single-worker conflicts")
    success = total["reads"] + total["writes"]
    require(success > 0, "no successful operations")
    return dict(**total, elapsed_ns=elapsed, throughput=success*1e9/elapsed,
                read_rate=total["reads"]*1e9/elapsed, write_rate=total["writes"]*1e9/elapsed,
                conflict_rate=conflicts/total["attempts"], limit_rate=limits/total["requests"])


def read(path, variant):
    rows = [decode(line) for line in path.read_bytes().splitlines()]
    return {case: validate(row, variant, *case) for case, row in zip(CASES, rows, strict=True)}


def schedule(left, right, pairs):
    return [(rep, side) for rep, side in base.order(left, right, pairs) if rep is not None]


def collect(root, directory, left, right, pairs=6):
    jobs = schedule(left, right, pairs)
    require(os.sched_getaffinity(0) == {0} and runner.PASS_FDS, "pin CPU 0 and hold measurement lock")
    before = binding(root, (left, right))
    directory.mkdir(parents=True)
    records = []
    with controls.window(directory/"environment.json"):
        for rep, variant in jobs:
            path = directory/base.name(rep, variant)
            with path.open("xb") as out:
                subprocess.run([executable(root, variant)], check=True, stdout=out,
                               timeout=30, pass_fds=runner.PASS_FDS)
            read(path, variant)
            records.append([path.name, file_hash(path)])
    require(before == binding(root, (left, right)), "mixed inputs changed")
    save(directory/"complete.json", seal(dict(left=left, right=right, pairs=pairs, binding=before,
         records=records, environment=file_hash(directory/"environment.json"))))
    return replay(root, directory, write=True)


def summarize(data, left, right, pairs):
    results, raw = [], []
    for words, workers in CASES:
        identity = dict(left=left, right=right, words=words, workers=workers)
        group = []
        for rep in range(pairs):
            a, b = (data[rep, v][words, workers] for v in (left, right))
            stats = {prefix+"_"+k: value for prefix, side in (("left", a), ("right", b))
                     for k, value in side.items()}
            stats.update(speed=b["throughput"]/a["throughput"],
                         limit_delta=b["limit_rate"]-a["limit_rate"],
                         conflict_delta=b["conflict_rate"]-a["conflict_rate"])
            raw.append(dict(**identity, pair=rep+1, first="right" if rep%2 else "left", **stats))
            group.append(stats)
        mid = {k: median(r[k] for r in group) for k in group[0]}
        if pairs == 12:
            speeds = sorted(r["speed"] for r in group)
            mid.update(speed_lo=speeds[2], speed_hi=speeds[9])
        results.append(dict(**identity, pairs=pairs, **mid))
    return {"mixed.csv": results, "pairs.csv": raw}


def replay(root, directory, *, write):
    meta = unseal(decode((directory/"complete.json").read_bytes()))
    left, right, pairs = (meta[k] for k in ("left", "right", "pairs"))
    jobs = schedule(left, right, pairs)
    require(meta["binding"] == binding(root, (left, right)), "mixed releases changed")
    env = directory/"environment.json"
    controls.snapshot(env)
    require(meta["environment"] == file_hash(env), "mixed environment changed")
    require({p.name for p in directory.glob("*.jsonl")} == {base.name(*j) for j in jobs},
            "missing or extra mixed traces")
    data = {}
    for (rep, variant), record in zip(jobs, meta["records"], strict=True):
        path = directory/base.name(rep, variant)
        require(record == [path.name, file_hash(path)], "changed trace or order")
        data[rep, variant] = read(path, variant)
    tables = summarize(data, left, right, pairs)
    for filename, rows in tables.items():
        buf = StringIO()
        writer = csv.DictWriter(buf, tuple(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
        path = directory/filename
        if write:
            with path.open("xb") as out:
                out.write(buf.getvalue().encode())
        require(path.read_bytes() == buf.getvalue().encode(), "mixed CSV changed")
    return tables["mixed.csv"]


def verify(root, directory):
    return replay(root, directory, write=False)
