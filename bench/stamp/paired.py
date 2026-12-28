"""Frozen-binary STAMP A/A and A/B comparisons. Run from the repository root."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import uuid
import zlib

if __package__:
    from . import audit, check_recording, runner as r, schedule
else:
    import audit, check_recording, runner as r, schedule

require = r.require
SIDES = ("left", "right")
WINDOW_SIZE = 96
INDEX_FEATURE = {"slot": "ss-index-slot", "group": "ss-index-group",
                 "both": "ss-index-both", "hints": "ss-index"}
RESETS = {"ss": {app: layout[0] for app, layout in audit.LAYOUTS.items()},
          "ss-grouped": {"kmeans": 2091, "labyrinth": 602}}


def source_digest():
    """Mirror the STAMP source hash embedded by crates/stm-bench/build.rs."""
    digest = hashlib.sha256()
    root = Path("crates/stm-bench")

    def visit(directory):
        for child in sorted((root / directory).iterdir()):
            name = f"{directory}/{child.name}"
            if child.is_dir() and not child.is_symlink():
                visit(name)
            elif child.suffix == ".rs" and child.is_file():
                digest.update(name.encode())
                digest.update(child.read_bytes())

    for name in ("../../Cargo.toml", "../../Cargo.lock", "build.rs",
                 "../../bench/stamp/inputs/intruder-signatures.txt",
                 "../../bench/stamp/inputs/random-n2048-d16-c16.txt",
                 "../../bench/stamp/inputs/labyrinth/random-x32-y32-z3-n96.txt",
                 "../../bench/stamp/inputs/labyrinth/random-x48-y48-z3-n64.txt"):
        digest.update((root / name).read_bytes())
    for crate in (".", "../stm-bench-clock", "../stm-backends", "../stm-spi", "../stm",
                  "../stm-delegation", "../stm-host", "../stm-alloc", "../effect-stm-sync",
                  "../stm-workloads", "../stm-compiler", "../stm-macros", "../stm-ir"):
        digest.update((root / crate / "Cargo.toml").read_bytes())
        visit(crate + "/src")
    return digest.hexdigest()


def identity(binary):
    digest = r.sha(binary.read_bytes())
    info = r.invoke("identity", binary=binary)
    require(info["version_groups"] and 'PROFILE="release"' in info["build"], "STAMP release build required")
    require(info["index"] in ("none", *INDEX_FEATURE) and type(info["reread"]) is bool, "unknown SS option")
    require(all(type(info.get(k)) is bool for k in schedule.READ_FEATURES), "missing SS read options")
    require(r.sha(binary.read_bytes()) == digest, "binary changed")
    return dict(info, binary_sha256=digest)


def check_builds(comparison, builds):
    require(comparison in schedule.COMPARISONS, "unknown comparison")
    left, right = (builds[side] for side in SIDES)
    for key in ("source_sha256", "generator_sha256", "build"):
        require(left[key] == right[key], f"different {key}")
    require(not left["reread"] and left["index"] == "none", "left must be the baseline")
    for name in schedule.READ_FEATURES:
        require(left.get(name) is False and right.get(name) is (name in schedule.READ_OPTIONS.get(comparison, ())),
                "wrong candidate read options")
    profile = "hints" if comparison in ("index", "combined") else "none"
    require(right["reread"] == (comparison in ("reread", "combined")) and
            right["index"] == profile, "wrong candidate")
    require((left["binary_sha256"] == right["binary_sha256"]) == (comparison == "aa"),
            "binary identity does not match A/A or A/B")


def binding(comparison, paths, plan):
    builds = {s: identity(p) for s, p in paths.items()}
    check_builds(comparison, builds)
    scripts = [*(Path("bench/stamp") / f"{name}.py" for name in
                 ("audit", "check_recording", "paired", "runner", "schedule")), Path("bench/hx90.py"),
               Path("bench/hx90_snapshot.py"), Path("bench/evaluation/recording.c")]
    return dict(format="stamp-paired-v1", comparison=comparison, builds=builds,
                scripts={str(p): r.sha(p.read_bytes()) for p in scripts if not p.name.startswith("test_")},
                plan_sha256=r.sha(r.packed(plan)), duration_ns=2_000_000_000, attempts=8,
                version_bits=64, output_cap_bytes=r.CAP)


def live_sources(build):
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    require(build["build"].splitlines()[0] == f"revision={head}", "different HEAD")
    require(build["source_sha256"] == source_digest(), "different Rust sources")


def check_row(row, build):
    case = row["case"]
    details = row["details"]
    schedule.check_backend(row)
    backend, app = details["backend"], case["app"]
    require(details["source_sha256"] == build["source_sha256"], "different source")
    require(details["build_reread"] == build["reread"] and details["build_index"] == build["index"],
            "different compiled configuration")
    require(details["reset_calls"] == RESETS[backend][app], "different reset unit")
    require(details["reread"] == (build["reread"] and backend == "ss"), "wrong reread setting")
    for name in schedule.READ_FEATURES:
        require(details.get("build_" + name) is build[name] and
                details.get(name) is (build[name] and backend == "ss"), "wrong read setting")
    indexed = backend == "ss-grouped" and app == "labyrinth"
    require(details["index"] == (build["index"] if indexed else "none"), "wrong index setting")
    require(re.fullmatch("[0-9a-f]{64}", details["input_sha256"]) and details["units_per_round"] > 0,
            "bad STAMP input")
    require("reserve" not in details or case["series"] == "reserve-diagnostic", "unexpected counters")
    if case["series"] == "reserve-diagnostic":
        stats, counts = details["reserve"], row["counts"]
        require(counts["rounds"] == 1 and counts["units"] == 64 and len(stats["m"]) == 217
                and all(type(n) is int and n >= 0 for n in stats["m"])
                and sum(stats["m"]) == counts["success"] and details["searches"] == 64 + details["reroutes"],
                "invalid reserve histogram")
        scans = ("slot_entries", "group_entries", "link_entries", "pending_entries",
                 "revalidate_entries", "finalize_entries")
        for name in ("rereads", "slot_filtered", "group_filtered", "slot_hints", "group_hints",
                     "slot_hits", "revalidate_calls", "position_hits", "prefetched", "predictions", "loop_prepared",
                     "loop_extensions", "scanned_entries", *scans):
            require(type(stats[name]) is int and stats[name] >= 0, "invalid optimization counter")
        require(sum(stats[k] for k in scans) == stats["scanned_entries"], "incorrect scan total")
        require(stats["position_hits"] <= stats["rereads"] <= stats["slot_hits"] <= stats["slot_entries"],
                "inconsistent hit counts")
        require(details["position"] or stats["position_hits"] == 0, "unexpected position hits")
        require(stats["prefetched"] <= stats["loop_prepared"] and
                stats["loop_extensions"] <= stats["revalidate_calls"] and
                (details["prefetch"] or not (stats["loop_prepared"] or stats["predictions"]
                                               or stats["loop_extensions"])),
                "unexpected loop prefetch")
        require(details["reread"] or details["selective"] or stats["rereads"] == stats["position_hits"],
                "unexpected rereads")
        if backend == "ss":
            # Packing removes duplicate grid words. Retries and failed
            # reservations can only add comparisons to the successful ones.
            words = 3 * sum(i * n for i, n in enumerate(stats["m"]))
            require(stats["slot_hits"] >= words, "missing repeated reads in successful reservations")
            if details["ordered"]:
                # Packed grid slots increase and precede every pair-array slot.
                # Each attempted write follows three hits, including on retries.
                require(stats["pending_entries"] == 0 and
                        words <= 3 * stats["link_entries"] <= stats["slot_hits"],
                        "unexpected ordered write scans")
            require(not details["position"] or stats["position_hits"] == stats["slot_hits"],
                    "unexpected position miss")
            require(not (details["reread"] or details["selective"]) or stats["rereads"] == stats["slot_hits"],
                    "missed a repeated read in the second pass")
            # Encountering a lock can truncate speculation even if the later
            # real read succeeds. Check for use separately when grading.
        for name in ("slot", "group"):
            require(details["index"] in (name, "both", "hints") or stats[name + "_filtered"] == 0,
                    "unexpected index")
            require(details["index"] == "hints" or stats[name + "_hints"] == 0, "unexpected hint")


def check_clock(probes, hx90):
    before = probes["session"]["before"]
    require(before["source"] == "hpet", "HPET required")
    # Rust retains the /proc line ending in its original clock evidence.
    require(before["boot"].removesuffix("\n") == hx90["boot"], "different boot")


def validate(record, cases, expected, verifier):
    check_clock(record["probes"], expected["hx90"])
    require(record["binding"] == expected, "foreign comparison, binary or plan")
    require(r.environment(record["probes"]) == expected["environment"], "environment changed")
    rows = record["rows"]
    require([row["case"] for row in rows] == cases, "missing, reordered or duplicate STAMP side")
    require(all(case["pair"]["comparison"] == expected["comparison"] for case in cases),
            "different STAMP comparison")
    builds = [expected["builds"][case["pair"]["side"]] for case in cases]
    require(record["hashes"] == [b["binary_sha256"] for b in builds], "swapped binary")
    for row, build in zip(rows, builds, strict=True):
        check_row(row, build)
        require(row["sources"] == ["hpet", "hpet"], "row clock changed")
        require(row["counts"]["units"] > 0 and row["rate"] > 0, "empty STAMP result")
        if row["case"]["mode"] == "all":
            require(row["latency"]["all"]["n"] == row["counts"]["calls"] > 0, "missing latency")
    for key in ("input_sha256", "source_sha256", "units_per_round", "reset_calls", "backend"):
        require(rows[0]["details"][key] == rows[1]["details"][key], f"different {key} in pair")
    # The verifier replays saved clock traces without consulting the live machine.
    r.invoke("verify", [dict(probes=record["probes"], cases=cases, rows=rows)], binary=verifier)
    return rows


def checks():
    first = schedule.paired_groups("aa", 12)[:96]
    cases = [{k: v for k, v in group[0].items() if k != "pair"} for group in first]
    return [dict(case, series="probe") for case in cases] + [
        dict(app=app, variant=0, workers=1, mode="none", seed=1, engine="ss-grouped", series="probe")
        for app in ("vacation", "intruder")]


def diagnostics():
    return [dict(app="labyrinth", variant=1, workers=7, mode="none", seed=1, engine=engine,
                 series="reserve-diagnostic") for engine in ("ss", "ss-grouped")]


def probe_cases():
    return [c for c in checks() if c["variant"] == int(c["mode"] == "all")]


def check_batch(rows, cases, build):
    require([row["case"] for row in rows] == cases, "incomplete STAMP probes")
    for row in rows:
        check_row(row, build)


def smoke(binary, build):
    cases = checks() + diagnostics()
    rows = r.invoke("smoke", [0, cases], binary=binary)
    check_batch(rows, cases, build)
    require(all(row["counts"]["rounds"] == 1 for row in rows), "unfinished STAMP round")
    print(binary, len(cases), "one-round checks passed", flush=True)


def snapshot(path):
    p = subprocess.run([sys.executable, "-B", "bench/hx90_snapshot.py", "--expect-clocksource", "hpet"],
                       capture_output=True, text=True, check=False)
    report = json.loads(p.stdout)
    report["boot"] = Path("/proc/sys/kernel/random/boot_id").read_text().removesuffix("\n")
    r.seal(path, report)
    require(not p.returncode, f"HX90 check failed {report['errors']}")
    return fixed(report)


def fixed(report):
    require(report["ok"] and not report["errors"] and report["clocksource"] == "hpet"
            and report["boot"], "invalid HX90 or HPET evidence")
    dynamic = {"interrupts", "softirqs", "tctl_millidegrees_c", "swap_pages", "utc"}
    return {k: v for k, v in report.items() if k not in dynamic}


def features(build):
    candidate = schedule.read_variant(build)
    if candidate:
        return ["stm-backends/" + schedule.READ_FEATURES[candidate]]
    result = []
    if build["reread"]:
        result.append("stm-backends/ss-reread")
    if build["index"] != "none":
        result.append("stm-backends/" + INDEX_FEATURE[build["index"]])
    return result


def preflight(paths, expected):
    probes = r.invoke("preflight", binary=paths["left"])
    check_clock(probes, expected["hx90"])
    evidence = {}
    cases = probe_cases()
    # Exercise both modes in all placements, the two fallbacks and the
    # dedicated counter path. Only the latter runs without a deadline.
    for side, binary in paths.items():
        build = expected["builds"][side]
        digest = build["binary_sha256"]
        if digest in evidence:
            continue
        release = audit.audit(binary, grouped=True, extra_features=features(build))
        require(release["binary_sha256"] == digest, "wrong release evidence")
        windows = check_recording.audit_recording(probes, cases + diagnostics(), binary=binary,
                                                   pass_fds=r.PASS_FDS)
        checked = r.invoke("probe", dict(probes=probes, cases=cases), binary=binary)
        check_batch(checked, cases, build)
        counts = r.invoke("diagnose", dict(probes=probes, cases=diagnostics()), binary=binary)
        check_batch(counts, diagnostics(), build)
        evidence[digest] = dict(audit=release, windows=windows, checks=checked, diagnostics=counts)
        print(binary, "preflight passed", windows, "recording windows", flush=True)
    return dict(probes=probes, evidence=evidence)


def replay_preflight(checked, expected, paths):
    probes = checked["probes"]
    check_clock(probes, expected["hx90"])
    require(r.environment(probes) == expected["environment"], "changed preflight environment")
    cases = probe_cases()
    results = {}
    for side, build in expected["builds"].items():
        digest = build["binary_sha256"]
        evidence = checked["evidence"][digest]
        require(evidence["audit"]["binary_sha256"] == digest and evidence["audit"]["grouped_apps"] == 2
                and evidence["windows"] == len(cases) + len(diagnostics()), "missing preflight evidence")
        check_batch(evidence["checks"], cases, build)
        rows = evidence["diagnostics"]
        check_batch(rows, diagnostics(), build)
        r.invoke("verify", [dict(probes=probes, cases=cases + diagnostics(), rows=evidence["checks"] + rows)],
                 binary=paths[side])
        results[side] = {row["case"]["engine"]: row["details"] for row in rows}
    return results


# Accept only the clock monitor's explicit transient failures. A panic,
# worker fault, capacity failure or an unknown error stops this run ID.
CLOCK_FAILURE = re.compile(
    r"(?:inconsistent: TSC elapsed \d+ ns, RAW \d+ ns, tolerance \d+ ns(?: \(CPU \d+ requests \d+\.\.\d+\))?"
    r"|inconsistent: CPU \d+ and \d+ offset changed \d+ ns, bound \d+ ns"
    r"|uncheckable: CPU \d+ requests \d+\.\.\d+ uncovered RAW interval \d+ ns"
    r"|uncheckable: CPU \d+ near request \d+: Wide"
    r"|uncheckable: wide bracket retries exhausted)\s*\Z")


def clock_failure(reason):
    return (reason.startswith("group exited 1 ")
            and not re.search(r"panic|worker |Invalid|application verification|Capacity|Starved|Stm\(", reason)
            and CLOCK_FAILURE.search(reason) is not None)


def check_failures(root, expected):
    for path in root.glob("failed-*.gz"):
        failed = r.read(path)
        require(failed["binding"] == expected and failed["retryable"] is True
                and clock_failure(failed["reason"]), f"fatal STAMP failure in {path}")


def measure(root, index, cases, paths, expected, probes, receipt):
    """Retry a whole pair once. Never retain a successful half as an input to a later pair."""
    for attempt in range(2):
        started = time.monotonic()
        rows, hashes = [], []
        try:
            for case in cases:
                side = case["pair"]["side"]
                binary = paths[side]
                digest = expected["builds"][side]["binary_sha256"]
                require(r.sha(binary.read_bytes()) == digest, "binary changed before measurement")
                hashes.append(digest)
                rows.extend(r.invoke("group", dict(probes=probes, cases=[case]), binary=binary))
                require(r.sha(binary.read_bytes()) == digest, "binary changed during measurement")
            record = dict(binding=expected, probes=probes, hashes=hashes, receipt=receipt,
                          rows=rows, seconds=time.monotonic() - started)
            validate(record, cases, expected, paths["left"])
        except Exception as error:
            retryable = isinstance(error, r.MeasurementError) and clock_failure(str(error))
            r.seal(root / f"failed-{index:04d}-{time.time_ns()}.gz",
                   dict(binding=expected, index=index, cases=cases, hashes=hashes, probes=probes,
                        receipt=receipt, retryable=retryable,
                        observations=rows + (getattr(error, "observations", None) or []),
                        reason=str(error)[:2048], seconds=time.monotonic() - started))
            if attempt or not retryable:
                raise
            print("対を再測定", index, str(error)[:256], file=sys.stderr, flush=True)
            probes = r.invoke("preflight", binary=paths["left"])
            check_clock(probes, expected["hx90"])
            require(r.environment(probes) == expected["environment"], "recalibration environment changed")
            continue
        r.seal(root / f"group-{index:04d}.gz", record, 2 * r.MAX_ROW)
        return probes


def check_window(root, receipt, expected, paths, preflights):
    require(re.fullmatch("[0-9a-f]{32}", receipt), "invalid measurement receipt")
    window = r.read(root / f"window-{receipt}.gz")
    require(window["receipt"] == receipt and window["run_id"] == expected["run_id"],
            "foreign measurement window")
    for phase in ("before", "after"):
        path = root / f"hx90-{receipt}-{phase}.gz"
        require(r.sha(path.read_bytes()) == window[phase] and fixed(r.read(path)) == expected["hx90"],
                "missing or changed HX90 evidence")
    key = window["preflight"]
    if key not in preflights:
        require(re.fullmatch("[0-9a-f]{64}", key), "invalid preflight reference")
        checked = r.read(root / f"preflight-{key}.gz")
        require(r.sha(r.packed(checked)) == key, "different preflight")
        preflights[key] = replay_preflight(checked, expected, paths)
    return window["groups"], preflights[key]


def inspect(root, groups, expected, paths, repair=False):
    check_failures(root, expected)
    collected, missing, inputs, windows = [], [], {}, {}
    diagnostics_by_side, preflights = None, {}
    require(all(re.fullmatch(r"group-[0-9]{4}\.gz", p.name) and int(p.stem[-4:]) < len(groups)
                for p in root.glob("group-*")), "extra or duplicate STAMP pair")
    for index, cases in enumerate(groups):
        path = root / f"group-{index:04d}.gz"
        if not path.exists():
            missing.append(index)
            continue
        record = r.read(path)
        rows = validate(record, cases, expected, paths["left"])
        receipt = record["receipt"]
        if receipt not in windows:
            try:
                windows[receipt] = check_window(root, receipt, expected, paths, preflights)
            except (OSError, ValueError, KeyError, TypeError, EOFError, zlib.error) as error:
                if not repair:
                    raise
                print("未完了の測定区間を無効化", receipt, str(error)[:256], file=sys.stderr, flush=True)
                windows[receipt] = None
        if windows[receipt] is None:
            path.rename(root / f"invalid-{index:04d}-{time.time_ns()}.gz")
            missing.append(index)
            continue
        accepted, diagnostic = windows[receipt]
        require(accepted.get(str(index)) == r.sha(path.read_bytes()), "pair outside closed window")
        diagnostics_by_side = diagnostics_by_side or diagnostic
        case, details = cases[0], rows[0]["details"]
        # Seeds on the two bundled fixed inputs repeat the same work.
        seed = case["seed"] if case["app"] in ("vacation", "intruder") else None
        key = (case["app"], case["variant"], seed)
        workload = (details["input_sha256"], details["units_per_round"])
        require(inputs.setdefault(key, workload) == workload, "input changed across conditions")
        for row in rows:
            row.pop("traces")
        collected.append(rows)
    return collected, missing, diagnostics_by_side


def reports(root, groups, rows, diagnostics_by_side, pairs):
    require(len(rows) == len(groups), "incomplete comparison")
    data = schedule.paired_csv(groups, rows).encode()
    require(schedule.paired_csv(groups, rows).encode() == data, "inconsistent re-aggregation")
    r.publish(root / f"paired-{pairs}.csv", data)
    r.publish(root / "paired.csv", data)
    r.publish(root / "diagnostics.json", r.packed(diagnostics_by_side) + b"\n")


def collect(root, groups, missing, current, paths, full):
    """Only a closed window can qualify the exact group files written in it."""
    live_sources(current["builds"]["left"])
    r.capacity(root, 2 * len(missing) * r.MAX_ROW + r.RESERVE)
    for first in range(0, len(missing), WINDOW_SIZE):
        receipt = uuid.uuid4().hex
        before = root / f"hx90-{receipt}-before.gz"
        after = root / f"hx90-{receipt}-after.gz"
        hx90 = snapshot(before)
        require(current.setdefault("hx90", hx90) == hx90, "changed HX90 settings")
        completed = {}
        try:
            if first == 0:
                try:
                    checked = preflight(paths, current)
                    probes = checked["probes"]
                    current.setdefault("environment", r.environment(probes))
                    check_clock(probes, hx90)
                    replay_preflight(checked, current, paths)
                except Exception as error:
                    r.seal(root / f"failed-preflight-{receipt}.gz",
                           dict(binding=current, retryable=False, reason=str(error)[:2048]))
                    raise
                key = r.sha(r.packed(checked))
                r.seal(root / f"preflight-{key}.gz", checked)
                manifest = root / "manifest.gz"
                if not manifest.exists():
                    r.seal(manifest, dict(binding=current, plan=full, started=time.time()))
            for done, index in enumerate(missing[first:first + WINDOW_SIZE], start=first):
                remaining = len(missing) - done
                r.capacity(root, 2 * remaining * r.MAX_ROW + r.RESERVE)
                if done % 12 == 0:
                    print(f"残り {remaining} 対", groups[index][0], flush=True)
                probes = measure(root, index, groups[index], paths, current, probes, receipt)
                completed[str(index)] = r.sha((root / f"group-{index:04d}.gz").read_bytes())
            require(binding(current["comparison"], paths, full) ==
                    {k: v for k, v in current.items() if k not in ("environment", "run_id", "hx90")},
                    "changed artifacts")
        finally:
            require(snapshot(after) == hx90, "HX90 settings changed during measurement")
        r.seal(root / f"window-{receipt}.gz",
               dict(receipt=receipt, run_id=current["run_id"], groups=completed, preflight=key,
                    before=r.sha(before.read_bytes()), after=r.sha(after.read_bytes())))


def check_completion(root, pairs, current, groups):
    completion = r.read(root / f"completion-{pairs}.gz")
    require(completion["run_id"] == current["run_id"] and completion["groups"] == len(groups)
            and completion["rows"] == len(groups) * 2, "different completion record")


def execute(root, operation, comparison, pairs, paths):
    full = schedule.paired_groups(comparison, 24)
    groups = full[:len(full) * pairs // 24]
    current = binding(comparison, paths, full)
    manifest = root / "manifest.gz"
    if operation == "run":
        require(not any(root.iterdir()), "choose an empty comparison directory")
        r.capacity(root, 2 * len(full) * r.MAX_ROW + r.RESERVE)
        current["run_id"] = uuid.uuid4().hex
        collect(root, groups, range(len(groups)), current, paths, full)
    meta = r.read(manifest)
    for key in ("environment", "run_id", "hx90"):
        current[key] = meta["binding"][key]
    require(meta["binding"] == current and meta["plan"] == full, "different manifest or binaries")
    # A sealed extension may coexist with the original 12-pair receipt.
    # Validate both ranges before returning the requested prefix.
    checked_groups = groups
    if operation == "verify" and pairs == 12 and (root / "completion-24.gz").exists():
        check_completion(root, 24, current, full)
        checked_groups = full
    rows, missing, diagnostic = inspect(root, checked_groups, current, paths, repair=operation == "resume")
    if missing and operation == "resume":
        collect(root, groups, missing, current, paths, full)
        rows, missing, diagnostic = inspect(root, groups, current, paths)
    require(not missing and diagnostic, f"{len(missing)} missing pairs or diagnostics")
    rows = rows[:len(groups)]
    print(f"{len(rows)}/{len(groups)} 対を検証済み", flush=True)
    if operation in ("verify", "summarize"):
        check_completion(root, pairs, current, groups)
    if operation != "verify":
        reports(root, groups, rows, diagnostic, pairs)
    if operation in ("run", "resume"):
        r.seal(root / f"completion-{pairs}.gz", dict(run_id=current["run_id"], groups=len(groups),
               rows=len(groups) * 2, elapsed=time.time() - meta["started"],
               failed=len(list(root.glob("failed-*.gz"))), bytes_before_receipt=r.usage(root)))
        print(f"{len(rows)} 対を検査・集計済み {r.usage(root):,} B", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("plan", "smoke", "run", "resume", "verify", "summarize"))
    parser.add_argument("output", type=Path, nargs="?")
    parser.add_argument("--candidate", choices=schedule.COMPARISONS, required=True)
    parser.add_argument("--pairs", type=int, choices=(12, 24), default=12)
    parser.add_argument("--left", type=Path)
    parser.add_argument("--right", type=Path)
    args = parser.parse_args()
    if args.action == "plan":
        groups = schedule.paired_groups(args.candidate, args.pairs)
        n = 2 * len(groups)
        print(f"{args.candidate} {len(groups)} 対 {n} 件 {n * 2} 秒 {n * r.MAX_ROW + r.RESERVE:,} B")
        return
    if not args.left or (args.candidate != "aa" and not args.right):
        parser.error("specify --left and (for A/B) --right")
    paths = dict(left=args.left, right=args.right or args.left)
    if args.action == "smoke":
        builds = {s: identity(p) for s, p in paths.items()}
        check_builds(args.candidate, builds)
        with r.measurement_lock():
            for side in SIDES:
                if side == "left" or args.candidate != "aa":
                    smoke(paths[side], builds[side])
        return
    root = args.output
    if not root:
        parser.error("output directory required")
    if args.action == "run":
        root.mkdir(parents=True, exist_ok=True)
    lock = os.open(root, os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        r.capacity(root, 0)
        if args.action in ("run", "resume"):
            os.sched_setaffinity(0, {0})
            with r.measurement_lock():
                execute(root, args.action, args.candidate, args.pairs, paths)
        else:
            execute(root, args.action, args.candidate, args.pairs, paths)
    finally:
        os.close(lock)


if __name__ == "__main__":
    main()
