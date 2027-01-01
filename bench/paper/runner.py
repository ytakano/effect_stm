"""Collect one checked observation at a time on the dedicated HX90 boot."""
import argparse
from collections import defaultdict
from datetime import datetime, timezone
import fcntl
import json
import math
import os
from pathlib import Path
import platform
import re
from statistics import median
import subprocess
import time

from bench import hx90, hx90_snapshot
from . import inputs, kmeans_checks
from .archive import (check_decision, confirm_review, inspect, journal_files, packed, pending_file,
                      read, record_round, remember, resume, review_note, save, sha, specification)
from .audit import check_audit, command, executable, identity
from .schedule import APPS, schedule
from .stats import pooled, require
from .verify import SCALING_INPUTS, validate

SECOND = 10**9


def utc():
    return datetime.now(timezone.utc).isoformat()


def clock_info(log):
    base = Path("/sys/devices/system/clocksource/clocksource0")
    return dict(journal=log, boot=Path("/proc/sys/kernel/random/boot_id").read_text().strip(),
                available=(base/"available_clocksource").read_text().strip(),
                current=(base/"current_clocksource").read_text().strip())


def kernel_log():
    return clock_info(command("journalctl", "--boot", "--dmesg", "--quiet", "--no-pager",
                              "--output=short-monotonic", "--grep=clocksource|[Tt][Ss][Cc].*unstable",
                              "--lines=256", "--reverse").decode())


class KernelMonitor:
    """Read all relevant kernel messages on any change, including the first check."""
    def __init__(self):
        self.cursor = None
        self.log = None

    def read(self):
        # Read the cursor first. An intervening kernel entry will be
        # noticed by this full read or at the next boundary, or both.
        last = command("journalctl", "--boot", "--dmesg", "--quiet", "--no-pager",
                       "--output=cat", "--lines=1", "--show-cursor").splitlines()
        require(last and last[-1].startswith(b"-- cursor: ") and len(last[-1]) > 11,
                "missing kernel cursor")
        if self.cursor != last[-1]:
            self.log = kernel_log()["journal"]
            self.cursor = last[-1]
        return clock_info(self.log)


def health(info):
    log = info["journal"]
    switch = re.search(r"clocksource: Switched to clocksource (\S+)", log)
    require(info["boot"] and len(log.splitlines()) < 256 and len(log.encode()) <= 256*1024
            and "hpet" in info["available"].split()
            and switch and switch[1] == info["current"] == "hpet"
            and not re.search("unstable|watchdog|skew", log[:switch.start()], re.I),
            "missing HPET switch or kernel instability report")
    return info


def check():
    info = hx90.check(clocksource="hpet")
    require(info["ok"], str(info["errors"]))
    return info


def feedback(workers):
    result = {}
    for cpu in hx90.CPUS[1:workers+1]:
        path = Path(f"/sys/devices/system/cpu/cpu{cpu}/acpi_cppc")
        ref, delivered = (int(x.split(":")[1]) for x in (path/"feedback_ctrs").read_text().split())
        result[str(cpu)] = [ref, delivered] + [int((path/k).read_text()) for k in
                                              ("reference_perf", "nominal_perf", "nominal_freq")]
    return result


def temperature():
    return next((int(label.with_name(label.name.replace("_label", "_input")).read_text())
                 for label in Path("/sys/class/hwmon").glob("hwmon*/temp*_label")
                 if hx90_snapshot.optional(label.parent/"name") == "k10temp"
                 and hx90_snapshot.optional(label) == "Tctl"), None)


def frequencies(before, after):
    """Process-wide CPPC estimate, including worker preparation and teardown."""
    mhz = {}
    for cpu, (ref, delivered, *ratio) in before.items():
        a, b, r, n, f = after[cpu]
        require(ratio == [r, n, f] and min(r, n, f) > 0 and a > ref and b > delivered,
                f"CPU {cpu} CPPC evidence")
        mhz[cpu] = (b-delivered) / (a-ref) * r / n * f
    return mhz


def decide(records, *, kmeans=False, scaling=False):
    """Consider every valid duration for limits and only completions for layout."""
    limits, medians = {}, defaultdict(list)
    incomplete = []
    plan = schedule("pilot", kmeans=kmeans, scaling=scaling)
    apps = ("kmeans",) if kmeans else APPS
    modes = ("task",) if scaling else ("tx", "task")
    require(set(records) == set(range(len(plan))), "missing pilot decisions")
    for index, item in enumerate(plan):
        rec = records[index]
        row = rec["row"]
        require(rec["item"] == item and row["status"] in ("complete", "exhausted", "timeout")
                and row["elapsed_ns"] > 0, "invalid pilot decision")
        key = item["app"] + "-" + item["mode"]
        limits[key] = max(limits.get(key, 300), (10*row["elapsed_ns"]+SECOND-1)//SECOND)
        if row["status"] != "complete":
            incomplete.append(dict(id=item["id"], status=row["status"], elapsed_ns=row["elapsed_ns"]))
        elif item["figure"] in (1, 2):
            medians[key].append(pooled([row], item["mode"])["median"])
    require(len(limits) == len(modes)*len(apps) and max(limits.values()) <= 6500, "unsupported timeout")
    orders = {}
    for mode in modes:
        counts = {a: len(medians[a+"-"+mode]) for a in apps}
        require(all(counts.values()), "pilot layout coverage")
        values = {a: median(medians[a+"-"+mode]) for a in apps}
        order = sorted(apps, key=values.get)
        orders[mode] = dict(medians=values, completed=counts,
                            rows=[order[i:i+4] for i in range(0, len(order), 4)])
    return dict(timeouts=limits, panels=orders, pilot_incomplete=incomplete)


def freeze(base, *, kmeans=False, scaling=False):
    options = dict(kmeans=kmeans, scaling=scaling)
    pilot = base/"pilot"
    binary = executable(False, **options)
    m, records, invalid, hashes = inspect(pilot, binary)
    require(m.get("kmeans", False) is kmeans and m.get("scaling", False) is scaling
            and m["stage"] == "pilot"
            and m["controller"] == controller(), "different pilot series")
    require(m["build"] == identity(False, binary), "pilot executable changed")
    require(not scaling or hashes == SCALING_INPUTS, "different scaling pilot inputs")
    settings = decide(records, **options)
    forecast = dict(study_seconds=math.ceil(sum(r["wall_ns"] for r in records.values())*39/SECOND),
                    study_bytes=39*sum(p.stat().st_size for d in ("rounds", "histograms")
                                       for p in (pilot/d).glob("*.gz")),
                    retakes=sum(map(len, invalid.values())))
    settings.update(forecast=forecast, inputs=hashes, pilot=sha(packed(m)),
                    build=m["build"]["binary"], schedule=sha(packed(schedule("study", **options))))
    path = base/"freeze.gz"
    if path.exists():
        require(read(path) == settings, "pilot decision changed")
    else:
        save(path, settings)
    print(json.dumps(settings, indent=2, sort_keys=True))


def controller():
    paths = [Path("bench/paper", mod+".py") for mod in
             ("archive", "audit", "inputs", "kmeans_checks", "runner", "schedule", "stats", "verify")]
    paths.extend(map(Path, ("bench/hx90.py", "bench/hx90_snapshot.py", "bench/stamp/audit.py",
                            "bench/evaluation/recording.c")))
    return {str(path): inputs.digest(path) for path in paths}


def setup(base, stage, *, kmeans=False, scaling=False):
    options = dict(kmeans=kmeans, scaling=scaling)
    diagnostic = stage == "diagnostic"
    binary = executable(diagnostic, **options)
    build = identity(diagnostic, binary)
    audit = read(base/("diagnostic-audit.gz" if diagnostic else "normal-audit.gz"))
    check_audit(audit, build, diagnostic, **options)
    inputs.verify()
    machine = check()
    m = dict(format=2, stage=stage, build=build, audit=sha(packed(audit)), cpu=machine,
             controller=controller(),
             plan=schedule(stage, **options), inputs={}, timeouts={}, python=platform.python_version(),
             source=inputs.REVISION, input_files=inputs.FILES)
    if kmeans:
        m["kmeans"] = True
    if scaling:
        m["scaling"] = True
    if stage in ("study", "diagnostic"):
        settings = read(base/"freeze.gz")
        pilot = read(base/"pilot"/"manifest.gz")
        if kmeans or scaling:
            expected = SCALING_INPUTS if scaling else {"kmeans": kmeans_checks.FULL_INPUT}
            keys = {app+"-task" for app in APPS} if scaling else {"kmeans-tx", "kmeans-task"}
            require(settings["inputs"] == expected
                    and settings["timeouts"].keys() == keys
                    and all(type(t) is int and 300 <= t <= 6500 for t in settings["timeouts"].values()),
                    "invalid frozen inputs or timeouts")
        require(pilot.get("kmeans", False) is kmeans and pilot.get("scaling", False) is scaling
                and pilot["stage"] == "pilot" and pilot["plan"] == schedule("pilot", **options)
                and settings["schedule"] == sha(packed(schedule("study", **options)))
                and settings["pilot"] == sha(packed(pilot))
                and settings["build"] == pilot["build"]["binary"]
                and (pilot["build"]["revision"] == build["revision"]
                     and pilot["build"]["binary"] != build["binary"] if diagnostic
                     else pilot["build"] == build)
                and pilot["controller"] == m["controller"] and pilot["cpu"] == machine,
                "different pilot settings")
        m.update(inputs=settings["inputs"], timeouts=settings["timeouts"], freeze=sha(packed(settings)))
    elif stage == "smoke":
        m["timeouts"] = {item["app"]+"-"+item["mode"]: 300 for item in m["plan"]}
    _, records, invalid, hashes = resume(base/stage, binary, m)
    return binary, m, records, invalid, hashes


def session(root, binary, series, cause):
    before = hx90_snapshot.snapshot(clocksource="hpet")
    require(before["ok"], str(before["errors"]))
    log = health(kernel_log())
    probe = json.loads(command(binary, "calibrate"))
    require(len(probe["calibration"]) == len(probe["pair_ns"]) == 8, "calibration")
    data = dict(series=series, before=before, watchdog=log, cause=cause, **probe)
    sid = sha(packed(data))
    save(root/"sessions"/f"{sid}.gz", data)
    return sid, data


def finish(root, sid, data):
    after = hx90_snapshot.snapshot(clocksource="hpet")
    log = kernel_log()
    save(root/"end"/f"{sid}.gz", dict(after=after, watchdog=log))
    require(after["ok"] and data["watchdog"] == log, "environment changed during session")


def execute(binary, spec, session_data):
    payload = packed(dict(spec, calibration=session_data["calibration"]))
    p = subprocess.run([binary], input=payload, capture_output=True, timeout=spec["timeout"]+180,
                       env=dict(os.environ, MALLOC_ARENA_MAX="1", LC_ALL="C"))
    if p.returncode or p.stderr:
        raise RuntimeError(f"round {p.returncode}, {p.stderr[-2048:]!r}")
    return json.loads(p.stdout)


def review(base, stage, ordinal, diagnosis, *, kmeans=False, scaling=False):
    """Record a diagnosis without starting a measurement or changing an outcome."""
    root = base/stage
    require(not (root/"seal.gz").exists() and pending_file(root) is None
            and not journal_files(root, "failure"), "closed or unresolved journal")
    paths = journal_files(root, "rounds")
    require(paths and paths[-1].name == f"{ordinal:06}.gz", "review only the last attempt")
    m = read(root/"manifest.gz")
    options = dict(kmeans=kmeans, scaling=scaling)
    binary = executable(stage == "diagnostic", **options)
    require(m.get("kmeans", False) is kmeans and m.get("scaling", False) is scaling
            and m["plan"] == schedule(stage, **options)
            and m["stage"] == stage and m["build"] == identity(stage == "diagnostic", binary)
            and m["controller"] == controller() and m["cpu"] == check(), "different campaign")
    inputs.verify()
    rec = read(paths[-1])
    note = review_note(rec, diagnosis)
    require(rec["ordinal"] == ordinal and rec["series"] == sha(packed(m))
            and re.fullmatch("[0-9a-f]{64}", rec["session"]), "wrong review target")
    session_path = rec["session"]+".gz"
    data = read(root/"sessions"/session_path)
    require(sha(packed(data)) == rec["session"] and data["series"] == rec["series"]
            and health(kernel_log()) == data["watchdog"], "clock session changed")
    confirm_review(binary, rec, data["calibration"])
    save(root/"reviews"/paths[-1].name, note)
    print(json.dumps(note, ensure_ascii=False))


def run(base, stage, limit, progress, *, kmeans=False, scaling=False):
    root = base/stage
    binary, m, records, invalid, hashes = setup(base, stage, kmeans=kmeans, scaling=scaling)
    plan = m["plan"]
    series = sha(packed(m))
    ordinal = len(records) + sum(map(len, invalid.values()))
    start = len(records)
    stop = min(start+limit, len(plan)) if limit else len(plan)
    print(f"{stage} {start}..{stop} of {len(plan)}, {series}", flush=True)
    if start == stop:
        return
    require(not any((root/"failure").glob("*.gz")), "inspect the terminal failure first")
    require(len(invalid[start]) < 4, "retake limit")
    sid, data = session(root, binary, series, invalid[start][-1] if invalid[start] else "start")
    monitor = KernelMonitor()
    try:
        for index in range(start, stop):
            item = plan[index]
            spec = specification(item, m)
            while True:
                t0 = time.monotonic_ns()
                attempt = len(invalid[index])+1
                require(attempt <= 4, "retake limit")
                require(check() == m["cpu"] and monitor.read() == data["watchdog"], "preflight changed")
                rec = dict(ordinal=ordinal, item=item, attempt=attempt, series=series, session=sid,
                           utc=utc())
                if stage == "pilot":
                    rec["tctl_before"] = temperature()
                    rec["before_cppc"] = feedback(spec["workers"])
                try:
                    row = rec["row"] = execute(binary, spec, data)
                    if stage == "pilot":
                        rec["after_cppc"] = feedback(spec["workers"])
                        rec["tctl_after"] = temperature()
                        rec["mhz"] = frequencies(rec["before_cppc"], rec["after_cppc"])
                    validate(row, spec, stage == "diagnostic", kmeans=kmeans, scaling=scaling)
                    remember(hashes, row)
                    after, log = hx90.check(clocksource="hpet"), monitor.read()
                    if after != m["cpu"] or log != data["watchdog"]:
                        rec.update(postflight=after, kernel=log, original_error=row["clock_error"])
                        row.update(status="environment", clock_error="postflight changed")
                except Exception as e:
                    save(root/"failure"/f"{ordinal:06}.gz", rec | dict(error=str(e)))
                    raise
                rec["wall_ns"] = time.monotonic_ns()-t0
                record_round(root, rec)
                ordinal += 1
                status = row["status"]
                if index == start or (index+1) % progress == 0 or status != "complete" or index+1 == stop:
                    print(f'{utc()} {index+1}/{len(plan)} {item["id"]} #{attempt} {status} '
                          f'{row["elapsed_ns"]/SECOND:.4f}s wall={rec["wall_ns"]/SECOND:.3f}s '
                          f'{row["clock_error"] or ""}', flush=True)
                check_decision(item, row)
                if status != "environment":
                    break
                invalid[index].append(row["clock_error"])
                require(attempt < 4, "retake limit reached")
                # Only a diagnosed transient clock failure is retried. Check
                # all settings, CPU mapping and reference before recalibrating.
                previous, sid = sid, None
                finish(root, previous, data)
                sid, data = session(root, binary, series, row["clock_error"])
    finally:
        if sid:
            finish(root, sid, data)
    require(identity(stage == "diagnostic", binary) == m["build"], "binary changed")
    require(controller() == m["controller"], "controller changed")
    inputs.verify()


def main():
    cli = argparse.ArgumentParser()
    cli.add_argument("stage", choices=("smoke", "pilot", "study", "diagnostic", "freeze"))
    cli.add_argument("root", type=Path)
    series = cli.add_mutually_exclusive_group()
    series.add_argument("--kmeans", action="store_true",
                        help="use only the K-means series, including the four VG configurations per STM")
    series.add_argument("--scaling", action="store_true",
                        help="run only experiment 2 with five engines on all apps")
    cli.add_argument("--limit", type=int, help="stop after this many new decisions")
    cli.add_argument("--progress", type=int, default=10)
    cli.add_argument("--review", type=int, metavar="ORDINAL", help="record a clock diagnosis and stop")
    cli.add_argument("--diagnosis", help="reason for the rejected clock interval and recovery checks")
    opts = cli.parse_args()
    if opts.scaling and opts.stage == "diagnostic":
        cli.error("--scaling has no diagnostic stage")
    options = dict(kmeans=opts.kmeans, scaling=opts.scaling)
    require((opts.limit is None or opts.limit > 0) and opts.progress > 0, "invalid limit")
    opts.root.mkdir(exist_ok=True, parents=True)
    with open("target/paper/measurement.lock", "a") as locked:
        fcntl.flock(locked, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if opts.review is not None or opts.diagnosis is not None:
            require(opts.review is not None and opts.diagnosis and opts.stage != "freeze"
                    and opts.limit is None, "supply --review and --diagnosis for a measurement stage")
            review(opts.root, opts.stage, opts.review, opts.diagnosis, **options)
        elif opts.stage == "freeze":
            freeze(opts.root, **options)
        else:
            run(opts.root, opts.stage, opts.limit, opts.progress, **options)


if __name__ == "__main__":
    main()
