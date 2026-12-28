"""Validate the indirect-update probe using indexed observations and pending destinations."""
from collections import defaultdict
import os
from statistics import median
import subprocess

from bench.applications.records import decode, file_hash, require
from bench.applications.reread import controls
from bench.stamp import runner, schedule

M = 64
CASES = ("ascending", "descending", "shuffled", "duplicate", "break")
PAIRS = 6


def keys(case):
    require(case in CASES, "unknown update case")
    result = list(range(M))
    if case == "duplicate":
        return [2*(i//4) + i%2 for i in result]
    if case == "descending":
        return result[::-1]
    if case == "shuffled":
        state = 12345
        for i in range(M-1, 0, -1):
            state = (1664525*state + 1013904223) % (1 << 32)
            j = (state >> 16) % (i+1)
            result[i], result[j] = result[j], result[i]
    return result


def model(case, variant):
    """Count prefix lengths. Never use a result from a measured implementation as a prediction."""
    options = schedule.READ_OPTIONS[variant] if variant != "baseline" else ()
    ordered, compact = "ordered" in options, "compact" in options
    position, prefetch = "position" in options, "prefetch" in options
    data = keys(case)
    observed, pending, mask = {}, {}, set()
    m = dict.fromkeys(("position_hits", "revalidate", "link", "pending", "loop_prepared",
                       "prefetched", "cas_attempts", "slot", "rereads", "scanned_entries"), 0)
    cursor = 0

    def pending_cost(slot):
        if ordered and slot > max(pending, default=0):
            return 0
        return pending.get(slot, len(pending))

    for second in (False, True):
        for i, key in enumerate(data):
            # The first pair is consumed normally. Extension boundaries in
            # this two-lane loop are 1, 8, 16 and 32. No prediction fails.
            ahead = prefetch and not second and i > 0
            if ahead and i in (1, 8, 16, 32):
                m["revalidate"] += len(observed)
            for slot in (M+i, key):
                m["pending"] += pending_cost(slot)
                if slot in pending:
                    if not compact:
                        cursor += 1
                    continue
                original = observed.get(slot)
                probe = second and position and cursor < len(observed)
                hit = probe and original == cursor
                m["slot"] += int(probe)
                m["position_hits"] += int(hit)
                if not hit and slot % 64 in mask:
                    m["slot"] += len(observed) if original is None else original+1
                if ahead:
                    m["prefetched"] += 1
                elif hit or (second and compact and original is not None):
                    m["rereads"] += 1
                else:
                    m["revalidate"] += len(observed)
                if second:
                    if not compact:
                        cursor += 1
                    elif original is not None:
                        cursor = max(cursor, original+1)
                mask.add(slot % 64)
                observed.setdefault(slot, len(observed))
            if not second and case == "break":
                break
            if second:
                m["pending"] += pending_cost(key)
                if key not in pending:
                    m["link"] += 1 if ordered else observed[key]+1
                    pending[key] = len(pending)+1
    m["loop_prepared"] = m["prefetched"]
    m["cas_attempts"] = len(pending)
    m["scanned_entries"] = len(observed) + sum(m[k] for k in ("slot", "pending", "link", "revalidate"))
    return m


def expected(case, variant, diagnostic):
    options = schedule.READ_OPTIONS[variant] if variant != "baseline" else ()
    requests = 1 if diagnostic else 5000
    visits = defaultdict(int)
    for key in keys(case):
        visits[key] += 1
    # Sum the per-request arithmetic series for each destination independently.
    checksum = 0
    for key, count in visits.items():
        initial = key + 1
        both = requests * count * (2*initial + (requests-1)*count) // 2
        checksum += both * (1 if case == "break" else 2) + requests * count*(count-1)//2
    return dict(case=case, m=M, requests=requests, checksum=checksum,
                compact="compact" in options, ordered="ordered" in options,
                position="position" in options, loop_prefetch="prefetch" in options,
                **(model(case, variant) if diagnostic else {}))


def check(rows, variant, diagnostic):
    for case, row in zip(CASES, rows, strict=True):
        reference = expected(case, variant, diagnostic)
        if not diagnostic:
            ns = row["elapsed_ns"]
            require(type(ns) is int and ns > 0, "invalid update timing")
            reference["elapsed_ns"] = ns
        require(row == reference and all(type(row[k]) is type(v) for k, v in reference.items()),
                f"wrong {variant} update trace: {row} vs. {reference}")


def order(left, right):
    for rep in range(PAIRS):
        sides = (left, right)
        for variant in sides[::-1] if rep % 2 else sides:
            yield rep, variant


def run(directory, binaries, collect):
    """One file per process. Bind side, order, executable and diagnostic counts on replay."""
    require(len(binaries) == 2, "two different builds required")
    left, right = binaries
    before = {v: file_hash(exe) for v, exe in binaries.items()}

    def invoke(variant, rep=None, *, execute=False):
        diagnostic = rep is None
        exe = binaries[variant]
        name = "diag" if diagnostic else str(rep)
        path = directory/f"{name}-{variant}.jsonl"
        if execute:
            with path.open("xb") as out:
                subprocess.run(["taskset", "-c", "2", exe, *(["diag"] if diagnostic else [])],
                               check=True, timeout=120, stdout=out, pass_fds=runner.PASS_FDS)
        rows = [decode(line) for line in path.read_bytes().splitlines()]
        check(rows, variant, diagnostic)
        return rows

    def receipt():
        return dict(binaries=before, files={p.name: file_hash(p) for p in directory.iterdir()
                                            if p.name != "complete.gz"})

    if collect:
        require(os.sched_getaffinity(0) == {0}, "pin the controller to CPU 0")
        directory.mkdir(parents=True)
        with runner.measurement_lock(), controls.window(directory/"environment.json"):
            for variant in binaries:
                invoke(variant, execute=True)
            for rep, variant in order(left, right):
                invoke(variant, rep, execute=True)
        require(before == {v: file_hash(exe) for v, exe in binaries.items()}, "changed update binary")
        runner.seal(directory/"complete.gz", receipt())
    require(receipt() == runner.read(directory/"complete.gz"), "incomplete or changed update data")
    controls.snapshot(directory/"environment.json")
    for variant in binaries:
        invoke(variant)
    rows = []
    values = {(rep, variant): {row["case"]: row for row in invoke(variant, rep)}
              for rep, variant in order(left, right)}
    for case in CASES:
        for rep in range(PAIRS):
            a, b = (values[rep, v][case] for v in binaries)
            rows.append(dict(left=left, right=right, case=case, pair=rep+1,
                             first="right" if rep % 2 else "left", requests=a["requests"],
                             left_ns=a["elapsed_ns"]/a["requests"], right_ns=b["elapsed_ns"]/b["requests"],
                             speed=a["elapsed_ns"]/b["elapsed_ns"]))
    print(left, "->", right, *(f"{c}={median(r['speed'] for r in rows if r['case']==c):.3f}" for c in CASES))
    return rows
