"""Run, resume and replay complete STAMP comparison groups on Linux."""

import argparse
from contextlib import contextmanager
import fcntl
import gzip
import hashlib
import itertools
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time
import uuid
import zlib

if __package__:
    from . import schedule
else:
    import schedule

BINARY = Path("target/release/stm-bench")
CAP = 5_000_000_000
TARGET = 4 * 3600
RESERVE = 60_000_000
MAX_ROW = 800_000
MAX_GROUP = 13 * MAX_ROW
GROUPED = False
PLAN = schedule.groups()
TOTAL = sum(map(len, PLAN))
MEASUREMENT_LOCK = Path("results/applications/.measurement.lock")
PASS_FDS = ()


@contextmanager
def measurement_lock():
    """Share the application lock with all timed children, even if Python exits."""
    global PASS_FDS
    MEASUREMENT_LOCK.parent.mkdir(parents=True, exist_ok=True)
    with MEASUREMENT_LOCK.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        PASS_FDS = (lock.fileno(),)
        try:
            yield
        finally:
            PASS_FDS = ()


def packed(data):
    return json.dumps(data, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


class MeasurementError(RuntimeError):
    def __init__(self, message, observations):
        super().__init__(message)
        self.observations = observations


def invoke(command, data=None, *, binary=None):
    p = subprocess.run([binary or BINARY, "stamp", command], input=packed(data),
                       capture_output=True, timeout=300, check=False, pass_fds=PASS_FDS)
    if p.returncode:
        raise MeasurementError(f"{command} exited {p.returncode} " + p.stderr.decode(errors="replace")[:2048],
                               json.loads(p.stdout) if command == "group" and p.stdout else [])
    return json.loads(p.stdout) if p.stdout else None


def usage(root):
    total = root.stat().st_blocks * 512
    for path in root.iterdir():
        require(not path.is_symlink() and path.is_file(), f"unexpected entry {path}")
        stat = path.stat()
        total += max(stat.st_size, stat.st_blocks * 512)
    return total


def capacity(root, need):
    require(usage(root) + need + 8192 <= CAP, "5 GB limit would be exceeded")
    require(shutil.disk_usage(root).free >= need + 8192, "insufficient disk space")


def publish(path, data):
    # Include the old version and the in-progress copy in the budget.
    capacity(path.parent, len(data))
    temp = path.with_name(f".{uuid.uuid4().hex}.partial")
    with temp.open("xb") as f:
        f.write(data)
        f.flush()
        os.fsync(f)
    os.replace(temp, path)
    fd = os.open(path.parent, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def seal(path, record, limit=MAX_GROUP):
    payload = packed(record)
    require(len(payload) <= 32_000_000, "oversized record")
    encoded = gzip.compress(sha(payload).encode() + b"\n" + payload, compresslevel=3, mtime=0)
    require(len(encoded) <= limit, "compressed record exceeds reservation")
    publish(path, encoded)


def read(path):
    with gzip.open(path) as f:
        blob = f.read(32_000_066)
    checksum, _, payload = blob.partition(b"\n")
    require(len(payload) <= 32_000_000 and sha(payload).encode() == checksum,
            f"checksum mismatch in {path}")
    return json.loads(payload)


def binding():
    return dict(format="stamp-groups-v1" if GROUPED else "stamp-v2", cases_sha256=sha(packed(PLAN)), binary_sha256=sha(BINARY.read_bytes()),
                scripts={p.name: sha(p.read_bytes()) for p in Path(__file__).parent.glob("*.py")
                         if not p.name.startswith("test_")}, duration_ns=2_000_000_000,
                attempts=8, version_bits=64, output_cap_bytes=CAP, target_seconds=TARGET)


def original_scripts(revision):
    """Replay a committed v1 archive without changing its recorded script set."""
    require(re.fullmatch("[0-9a-f]{40}", revision), "invalid archive revision")
    names = subprocess.check_output(["git", "ls-tree", "--name-only", revision + ":bench/stamp"],
                                    text=True).splitlines()
    return {name: sha(subprocess.check_output(["git", "show", revision + ":bench/stamp/" + name]))
            for name in names if name.endswith(".py") and not name.startswith("test_")}


def forecast(elapsed, count, measured_seconds, remaining, projected_bytes):
    per = max(2, measured_seconds / count) if count else 2 + 2404 / TOTAL
    seconds = elapsed + remaining * per + 1800
    warning = f" 4時間を約{(seconds-TARGET)/60:.1f}分超過見込み。全条件を継続" if seconds > TARGET else ""
    return f"残り{remaining}件 合計予測{seconds/3600:.2f}時間 保存予測{projected_bytes:,} B{warning}"


def allocation_cases():
    if GROUPED:
        for app, workers, mode in itertools.product(schedule.APPS, schedule.WORKERS, ("none", "all", "sample")):
            yield dict(app=app, variant=int(mode != "none"), workers=workers, engine="ss-grouped",
                       mode=mode, series="smoke", seed=1)
        return
    for i, (app, workers) in enumerate(itertools.product(schedule.APPS, schedule.WORKERS)):
        for j, engine in enumerate(schedule.ENGINES):
            yield dict(app=app, variant=(i+j) % 2, workers=workers, engine=engine,
                       mode=("none", "sample", "all")[(i+j) % 3], series="smoke", seed=1)


def smoke():
    cases = list(allocation_cases())
    for duration, selected in [(0, cases), (50_000_000, [c for c in cases if c["workers"] == 7])]:
        for app in schedule.APPS:
            batch = [c for c in selected if c["app"] == app]
            rows = invoke("smoke", [duration, batch])
            require([r["case"] for r in rows] == batch, "smoke coverage")
            if not duration:
                require(all(r["counts"]["rounds"] == 1 for r in rows), "incomplete smoke")
            print(app, duration, len(rows), "passed", flush=True)


def diagnostic_cases():
    if GROUPED:
        return []
    return [dict(app=a, variant=v, workers=w, seed=101, series="diagnostic",
                 engine="tl2-diagnostic", mode="none")
            for a, v, w in itertools.product(schedule.APPS, (0, 1), (1, 7))]


def dedicated_check():
    source = Path("/sys/devices/system/clocksource/clocksource0/current_clocksource").read_text().strip()
    require(source in ("hpet", "acpi_pm"), "independent clocksource required")
    p = subprocess.run([sys.executable, "bench/hx90.py", "check", "--expect-clocksource", source],
                       text=True, capture_output=True, check=False)
    require(p.returncode == 0, f"HX90 check failed {p.stdout[-2048:]} {p.stderr[-512:]}")
    return json.loads(p.stdout)


def preflight():
    if __package__:
        from .audit import audit
    else:
        from audit import audit
    evidence = audit(BINARY, grouped=GROUPED)
    probes = invoke("preflight")
    # Cover all four placements and workloads with real clock and lock checks.
    cases = [dict(app=app, variant=1, workers=w, engine=engine, mode=mode,
                  series="probe", seed=101)
             for app, w in zip(schedule.APPS, schedule.WORKERS)
             for engine, mode in zip(("mutex", "ss-multi", "norec-single"), ("none", "all", "sample"))]
    if GROUPED:
        cases = [dict(c, series="probe", seed=101) for c in allocation_cases()]
    checked = invoke("probe", dict(probes=probes, cases=cases))
    require([r["case"] for r in checked] == cases, "incomplete preflight")
    if GROUPED:
        for row in checked:
            schedule.check_backend(row)
    diagnostics = [] if GROUPED else invoke("diagnose", dict(probes=probes, cases=diagnostic_cases()))
    require([r["case"] for r in diagnostics] == diagnostic_cases(), "incomplete diagnostics")
    for r in diagnostics:
        r["attempt_fraction"] = sum(w["diagnostic"]["attempt_ns"] for w in r["workers"]) / sum(
            w["elapsed_ns"] for w in r["workers"])
    print("校正・常駐・短縮測定 合格", probes["costs"], "prior_warning", probes["prior_warning"], flush=True)
    return dict(probes=probes, audit=evidence, checks=checked, diagnostics=diagnostics)


def environment(probes):
    hw = json.loads(packed(probes["hardware"]))
    for cpu in [hw["control"], *hw["cpus"]]:
        cpu.pop("frequency_khz", None)
    return sha(packed([hw, probes["session"]["before"]["source"]]))


def validate(record, cases, expected):
    require(record["binding"] == expected, "different build or schedule")
    require(environment(record["probes"]) == expected["environment"], "hardware or clock changed")
    rows = record["rows"]
    require(len({r["details"]["input_sha256"] for r in rows}) == 1, "different inputs in group")
    require([r["case"] for r in rows] == cases, "missing, reordered or foreign cases")
    for row in rows:
        if GROUPED or (row["case"]["engine"] == "ss" and expected.get("format") != "stamp-v1"):
            schedule.check_backend(row)
    invoke("verify", [dict(probes=record["probes"], cases=cases, rows=rows)])
    return rows


def latest(root, index):
    paths = sorted(root.glob(f"group-{index:04d}-*.gz"))
    return paths[-1] if paths else None


def inspect(root, expected, resume=False):
    rows, missing, seconds, size = [], [], 0., 0
    for index, cases in enumerate(PLAN):
        path = latest(root, index)
        if path is None:
            missing.append(index)
            continue
        try:
            record = read(path)
            valid = validate(record, cases, expected)
        except (OSError, ValueError, KeyError, TypeError, RuntimeError, EOFError, zlib.error) as e:
            if not resume:
                raise
            print("組全体を再測定", path, str(e)[:256], file=sys.stderr)
            missing.append(index)
            continue
        seconds += record["seconds"]
        size += path.stat().st_size
        for row in valid:
            # Clock records have already been replayed. Keep only the report
            # fields in memory as we scan the remaining groups.
            row.pop("traces", None)
            rows.append(row)
    hashes = {}
    for row in rows:
        c = row["case"]
        key = (c["app"], c["variant"], c["seed"])
        digest = row["details"]["input_sha256"]
        require(hashes.setdefault(key, digest) == digest, "input changed across groups")
    return rows, missing, seconds, size


def reports(root, rows):
    require(len(rows) == TOTAL, "incomplete schedule")
    failures = sum(1 for p in root.glob("failed-*.gz") if read(p))
    attempts = len(PLAN) + failures
    coverage = (f"予定 {len(PLAN)}組、検証済み {len(PLAN)}組、欠測 0組。"
                f"失敗 {failures}/{attempts}回（{failures/attempts:.2%}）。\n")
    for name, render in (("summary.md", schedule.summary), ("summary.csv", schedule.csv_summary)):
        data = render(rows).encode()
        require(render(rows).encode() == data, "inconsistent re-aggregation")
        if name == "summary.md":
            data += b"\n" + coverage.encode()
        publish(root / name, data)
    print(f"{len(rows)}件 検証・再集計済み 保存量 {usage(root):,} B")


def dedicated_preflight():
    if __package__:
        from .check_recording import audit_recording
    else:
        from check_recording import audit_recording
    hx90 = dedicated_check()
    checked = preflight()
    checked["hx90"] = hx90
    checked["recording_windows"] = audit_recording(checked["probes"], list(allocation_cases()) + diagnostic_cases(),
                                                   pass_fds=PASS_FDS)
    return checked


def execute(root, op):
    start = time.time()
    lock = os.open(root, os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        capacity(root, 0)
        expected = binding()
        manifest = root / "manifest.gz"
        if op == "run":
            require(not any(root.iterdir()), "run needs an empty output directory")
            revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
            require(not subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=no"]),
                    "commit tracked changes before measurement")
            capacity(root, TOTAL * MAX_ROW + RESERVE)
            checked = dedicated_preflight()
            expected["environment"] = environment(checked["probes"])
            seal(manifest, dict(binding=expected, revision=revision, plan=PLAN, start=start,
                                preflight=checked))
        meta = read(manifest)
        if op in ("verify", "summarize"):
            if meta["binding"]["scripts"] != expected["scripts"]:
                expected["scripts"] = original_scripts(meta["revision"])
                if not GROUPED and meta["binding"]["format"] == "stamp-v1":
                    expected["format"] = "stamp-v1"
        expected["environment"] = meta["binding"]["environment"]
        require(meta["binding"] == expected and meta["plan"] == PLAN, "manifest mismatch")
        first = meta["preflight"]
        require(first["audit"]["binary_sha256"] == expected["binary_sha256"] and
                environment(first["probes"]) == expected["environment"] and
                first["recording_windows"] == len(list(allocation_cases())) + len(diagnostic_cases()) and
                first["hx90"]["ok"], "incomplete preflight evidence")
        start = meta["start"]
        rows, missing, seconds, size = inspect(root, expected, op == "resume")
        print(f"有効 {len(PLAN)-len(missing)}/{len(PLAN)}組、未測定・再測定 {len(missing)}組", flush=True)
        if op in ("verify", "summarize"):
            require(not missing, f"{len(missing)} missing groups")
            if op == "summarize":
                reports(root, rows)
            else:
                print(f"{len(rows)}件 検証済み")
            return
        remaining = TOTAL-len(rows)
        capacity(root, remaining * MAX_ROW + RESERVE)
        if missing:
            if op == "resume":
                checked = dedicated_preflight()
            probes = checked["probes"]
            require(environment(probes) == expected["environment"], "incompatible resume environment")
            if op == "resume":
                seal(root / f"preflight-{time.time_ns()}.gz", checked)
        count = len(rows)
        for index in missing:
            cases = PLAN[index]
            capacity(root, remaining * MAX_ROW + RESERVE)
            projected = usage(root) + int(remaining * (size/count if count else MAX_ROW))
            print(f"{index+1}/{len(PLAN)}", forecast(time.time()-start, count, seconds, remaining, projected), flush=True)
            for attempt in range(2):
                then = time.monotonic()
                capacity(root, remaining * MAX_ROW + RESERVE)
                batch = []
                try:
                    require(sha(BINARY.read_bytes()) == expected["binary_sha256"], "binary changed")
                    batch = invoke("group", dict(probes=probes, cases=cases))
                    record = dict(binding=expected, probes=probes, rows=batch, seconds=time.monotonic()-then)
                    validate(record, cases, expected)
                except (RuntimeError, ValueError, subprocess.TimeoutExpired) as e:
                    seal(root / f"failed-{index:04d}-{time.time_ns()}.gz",
                         dict(index=index, reason=str(e)[:2048], seconds=time.monotonic()-then,
                              probes=probes, observations=getattr(e, "observations", None) or batch))
                    if attempt:
                        raise
                    print("組を取り直します", str(e)[:256], file=sys.stderr)
                    probes = invoke("preflight")
                    require(environment(probes) == expected["environment"], "recalibration environment changed")
                    continue
                break
            path = root / f"group-{index:04d}-{time.time_ns()}.gz"
            seal(path, record, len(cases)*MAX_ROW)
            seconds += time.monotonic()-then
            size += path.stat().st_size
            remaining -= len(cases)
            count += len(cases)
        rows, missing, _, _ = inspect(root, expected)
        require(not missing, "incomplete run")
        final = dedicated_check()
        reports(root, rows)
        seal(root / "completion.gz", dict(hx90=final, groups=len(PLAN), rows=len(rows),
                                          seconds=time.time()-start, bytes_before_receipt=usage(root)))
        print(f"経過 {(time.time()-start)/3600:.2f}時間、失敗記録 {len(list(root.glob('failed-*.gz')))}件")
    finally:
        os.close(lock)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["plan", "smoke", "preflight", "run", "resume", "verify", "summarize"])
    parser.add_argument("output", nargs="?", type=Path)
    parser.add_argument("--version-groups", action="store_true")
    args = parser.parse_args()
    global GROUPED, PLAN, TOTAL
    if args.version_groups:
        GROUPED = True
        PLAN = schedule.version_groups()
        TOTAL = sum(map(len, PLAN))
    if args.action == "plan":
        print(f"{len(PLAN)}組 {TOTAL}件 × 2秒 = {TOTAL*2}秒、4時間目標、5 GB上限")
        print(forecast(900, 0, 0, TOTAL, TOTAL*MAX_ROW+RESERVE))
    elif args.action == "smoke":
        with measurement_lock():
            smoke()
    elif args.action == "preflight":
        with measurement_lock():
            preflight()
    else:
        if args.output is None:
            parser.error("output directory required")
        if args.action == "run":
            args.output.mkdir(parents=True, exist_ok=True)
        if args.action in ("run", "resume"):
            os.sched_setaffinity(0, {0})
            with measurement_lock():
                execute(args.output, args.action)
        else:
            execute(args.output, args.action)


if __name__ == "__main__":
    main()
