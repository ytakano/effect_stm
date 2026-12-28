"""Compare paired single-worker DSL probes. Call collect inside runner.measurement_lock()."""
from collections import Counter
import csv
from io import StringIO
import os
from pathlib import Path
from statistics import median
import subprocess

from bench.applications.records import decode, encode, file_hash, require, seal, unseal
from bench.applications.reread import controls
from bench.applications.runner import save
from bench.stamp import runner

PROBE = Path(__file__).resolve().with_suffix(".rs")
VARIANTS = ("ordered", "static", "adaptive")
UPDATES = ("ascending", "descending", "shuffled", "duplicate", "sparse", "alternating")
CASES = ([(name, 64, 64) for name in UPDATES] +
         [("scan", n, 64) for n in (1, 8, 15, 16, 17, 64)] +
         [("scan-break", 64, stop) for stop in (0, 1, 16)])
COUNTS = ("slot_first", "slot_hits", "slot", "position_hits", "rereads", "pending", "link",
          "revalidate", "revalidate_calls", "finalize", "loop_prepared", "loop_extensions",
          "prefetched", "cas_attempts", "scanned_entries")


def keys(name):
    result = list(range(64))
    if name == "duplicate":
        return list(range(32)) * 2
    if name == "sparse":
        result[7], result[39] = 0, 32
    if name == "descending":
        result.reverse()
    if name == "shuffled":
        state = 12345
        for i in range(63, 0, -1):
            state = (1664525*state + 1013904223) % (1 << 32)
            j = (state >> 16) % (i+1)
            result[i], result[j] = result[j], result[i]
    return result


def update_counts(data, base, adaptive):
    """Predict one request using insertion-order dictionaries, including pending reads."""
    d = dict.fromkeys(COUNTS, 0)
    compact = adaptive and len(set(data)) < len(data)
    positions, pending, seen = {}, {}, set()
    cursor = 0

    def cost(slot):
        return 0 if slot > max(pending, default=0) else pending.get(slot, len(pending))

    for second in (False, True):
        for i, key in enumerate(data):
            for slot in (base+i, key):
                d["pending"] += cost(slot)
                if slot in pending:
                    cursor += int(not compact)
                    continue
                index = positions.get(slot)
                probe = second and cursor < len(positions)
                hit = probe and cursor == index
                d["slot"] += int(probe)
                d["position_hits"] += int(hit)
                if not hit and slot % 64 in seen:
                    d["slot"] += len(positions) if index is None else index+1
                d["slot_first" if index is None else "slot_hits"] += 1
                if second:
                    # Every shared second-pass read has an existing observation.
                    cursor = max(cursor, index+1) if compact else cursor+1
                if hit or (second and compact):
                    d["rereads"] += 1
                else:
                    d["revalidate"] += len(positions)
                    d["revalidate_calls"] += 1
                positions.setdefault(slot, len(positions))
                seen.add(slot % 64)
            if second:
                d["pending"] += cost(key)
                if key not in pending:
                    pending[key] = len(pending)+1
    d["finalize"] = len(positions)
    d["link"] = d["cas_attempts"] = len(pending)
    d["scanned_entries"] = sum(d[k] for k in ("slot", "pending", "link", "revalidate", "finalize"))
    return d


def scan_counts(n, stop, variant):
    reads = min(n, stop+1)
    d = dict.fromkeys(COUNTS, 0)
    d["slot_first"] = reads
    if variant == "static" or (variant == "adaptive" and n >= 16):
        for start, end in ((1, 16), (16, 32), (32, 64)):
            if start < reads:
                d["loop_extensions"] += 1
                d["loop_prepared"] += min(end, n)-start
                d["revalidate"] += start
        d["revalidate_calls"] = 1 + d["loop_extensions"]
        d["prefetched"] = reads-1
    else:
        d["revalidate"] = reads*(reads-1)//2
        d["revalidate_calls"] = reads
    d["scanned_entries"] = d["revalidate"]
    return d


def expected(case, variant, diagnostic):
    require(case in CASES and variant in VARIANTS, "unknown probe")
    name, n, stop = case
    primary, other = keys(name), keys("duplicate")
    cells = list(range(1, 65)) + primary + other
    counts = dict.fromkeys(COUNTS, 0)
    if name in UPDATES:
        alternating = name == "alternating"
        requests = (4 if alternating else 1) if diagnostic else 3000
        visits = Counter()
        checksum = 0
        # Pass two contributes all pre-increment values in order. Pass one
        # repeats the starting value, missing the within-request increments.
        for data, base in [(primary, 64)] + ([(other, 128)] if alternating else []):
            repeats = requests // (2 if alternating else 1)
            for key, count in Counter(data).items():
                visits[key] += repeats * count
                checksum -= repeats * count * (count-1)//2
            if diagnostic:
                for k, v in update_counts(data, base, variant == "adaptive").items():
                    counts[k] += repeats*v
        for key, total in visits.items():
            checksum += total * (2*cells[key] + total - 1)
            cells[key] += total
    else:
        requests = 1 if diagnostic else 100_000 // min(n, stop+1)
        length = min(n, stop)
        checksum = requests * length * (length+1)//2
        counts = scan_counts(n, stop, variant)
    return {"case": name, "n": n, "stop": stop, "ordered": True, "position": True,
            "static": variant != "ordered", "adaptive": variant == "adaptive",
            "loop_prefetch": variant != "ordered", "reread": False, "selective": False,
            "requests": requests, "checksum": checksum, "cells": cells, **(counts if diagnostic else {})}


def check(rows, variant, diagnostic):
    for case, row in zip(CASES, rows, strict=True):
        reference = expected(case, variant, diagnostic)
        if not diagnostic:
            ns = row.get("elapsed_ns")
            require(type(ns) is int and ns > 0, "invalid probe timing")
            reference["elapsed_ns"] = ns
        # Canonical JSON distinguishes bool, integer and float, including inside arrays.
        require(encode(row) == encode(reference), f"wrong {variant} pattern {case}")


def executable(root, variant):
    require(variant in VARIANTS, "unknown selection")
    return root/"pattern-bin"/variant


def release(root, variant):
    meta = root/"bin"/variant/"build.json"
    record = unseal(decode(meta.read_bytes()))
    source = file_hash(root/"source.json")
    require(record["source"] == source and record["variant"] == variant
            and record["features"] == ["stm-backends/ss-"+variant], "unexpected release")
    return dict(source=source, release=file_hash(meta), variant=variant, probe=file_hash(PROBE))


def build(root, variant):
    """Link against the matching release in the isolated source working directory."""
    exe = executable(root, variant)
    exe.parent.mkdir(parents=True, exist_ok=True)
    meta = exe.with_suffix(".json")
    if meta.exists():
        binding(root, (variant,))
        return
    identity = release(root, variant)
    deps = Path("target")/root.name/variant/"release/deps"
    libs, hashes = [], {}
    for name in ("stm", "stm_backends"):
        [lib] = deps.glob(f"lib{name}-*.rlib")
        hashes[str(lib)] = file_hash(lib)
        libs.extend(["--extern", f"{name}={lib}"])
    command = ["rustc", "+stable", "--edition", "2024", "-D", "warnings", "-C", "panic=abort",
               "-O", "-L", f"dependency={deps}", *libs, str(PROBE), "-o", str(exe)]
    require(not exe.exists(), "unregistered probe executable")
    subprocess.run(command, check=True, timeout=180)
    require(identity == release(root, variant) and all(file_hash(k) == v for k, v in hashes.items()),
            "changed probe inputs")
    save(meta, seal(dict(**identity, command=command, libraries=hashes, executable=file_hash(exe))))


def binding(root, sides):
    builds = {}
    for variant in sides:
        exe = executable(root, variant)
        meta = exe.with_suffix(".json")
        saved = unseal(decode(meta.read_bytes()))
        current = dict(**release(root, variant), executable=file_hash(exe))
        require(all(saved[k] == v for k, v in current.items()), "changed probe or release")
        builds[variant] = file_hash(meta)
    return dict(builds=builds, model=file_hash(__file__))


def order(left, right, pairs):
    require(left in VARIANTS and right in VARIANTS and left != right, "expected two different builds")
    require(type(pairs) is int and pairs in (6, 12), "expected six or twelve pairs")
    yield None, left
    yield None, right
    for rep in range(pairs):
        for variant in ((right, left) if rep % 2 else (left, right)):
            yield rep, variant


def name(rep, variant):
    return f"{'diag' if rep is None else rep}-{variant}.jsonl"


def read(path, variant, diagnostic):
    rows = [decode(line) for line in path.read_bytes().splitlines()]
    check(rows, variant, diagnostic)
    return rows


def collect(root, directory, left, right, pairs=6):
    jobs = list(order(left, right, pairs))
    require(os.sched_getaffinity(0) == {0} and runner.PASS_FDS, "pin CPU 0 and hold measurement lock")
    before = binding(root, (left, right))
    directory.mkdir(parents=True)
    records = []
    with controls.window(directory/"environment.json"):
        for rep, variant in jobs:
            path = directory/name(rep, variant)
            args = ["taskset", "-c", "2", executable(root, variant)]
            if rep is None:
                args.append("diag")
            with path.open("xb") as out:
                subprocess.run(args, check=True, timeout=120, stdout=out, pass_fds=runner.PASS_FDS)
            read(path, variant, rep is None)
            records.append([path.name, file_hash(path)])
    require(before == binding(root, (left, right)), "probe changed during collection")
    save(directory/"complete.json", seal(dict(left=left, right=right, pairs=pairs, binding=before,
         records=records, environment=file_hash(directory/"environment.json"))))
    return replay(root, directory, write=True)


def summary(data, left, right, pairs):
    results, raw, diagnostics = [], [], []
    for i, (case, n, stop) in enumerate(CASES):
        identity = dict(case=case, n=n, stop=stop)
        for variant in (left, right):
            d = data[None, variant][i]
            diagnostics.append(dict(variant=variant, **identity, requests=d["requests"],
                                    **{k: d[k] for k in COUNTS}))
        samples = []
        for rep in range(pairs):
            a, b = (data[rep, v][i] for v in (left, right))
            requests = a["requests"]
            samples.append(dict(left=left, right=right, **identity, pair=rep+1,
                                first="right" if rep % 2 else "left", requests=requests,
                                left_ns=a["elapsed_ns"]/requests, right_ns=b["elapsed_ns"]/requests,
                                speed=a["elapsed_ns"]/b["elapsed_ns"]))
        raw.extend(samples)
        ratios = sorted(r["speed"] for r in samples)
        bounds = dict(speed_lo=ratios[2], speed_hi=ratios[9]) if pairs == 12 else {}
        results.append(dict(left=left, right=right, **identity, pairs=pairs, requests=requests,
                            left_ns=median(r["left_ns"] for r in samples),
                            right_ns=median(r["right_ns"] for r in samples),
                            speed=median(ratios), **bounds))
    return {"patterns.csv": results, "pairs.csv": raw, "diagnostics.csv": diagnostics}


def replay(root, directory, *, write):
    meta = unseal(decode((directory/"complete.json").read_bytes()))
    left, right, pairs = (meta[k] for k in ("left", "right", "pairs"))
    jobs = list(order(left, right, pairs))
    require(meta["binding"] == binding(root, (left, right)), "changed selection binding")
    env = directory/"environment.json"
    controls.snapshot(env)
    require(meta["environment"] == file_hash(env), "changed environment")
    require({p.name for p in directory.glob("*.jsonl")} == {name(*j) for j in jobs},
            "missing or extra pattern traces")
    data = {}
    for (rep, variant), record in zip(jobs, meta["records"], strict=True):
        path = directory/name(rep, variant)
        require(record == [path.name, file_hash(path)], "changed pattern or pair order")
        data[rep, variant] = read(path, variant, rep is None)
    tables = summary(data, left, right, pairs)
    for filename, rows in tables.items():
        buf = StringIO()
        writer = csv.DictWriter(buf, tuple(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
        path = directory/filename
        if write:
            with path.open("xb") as out:
                out.write(buf.getvalue().encode())
        require(path.read_bytes() == buf.getvalue().encode(), f"changed {filename}")
    return tables["patterns.csv"]


def verify(root, directory):
    return replay(root, directory, write=False)
