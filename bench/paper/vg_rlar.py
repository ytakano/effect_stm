"""Isolated, paired K-means comparison. Never opens a paper study for writing."""
import argparse
from collections import defaultdict
import fcntl
import gzip
from itertools import permutations, product
import json
import math
from pathlib import Path
import platform
from random import Random
import re

from . import archive, audit, inputs, report, runner, stats, verify
from .archive import packed, publish, read, save, sha
from .schedule import shuffled
from .stats import require

SOURCE = "kmeans/inputs/random-n65536-d32-c16.txt"
# Independent sequential calculation for the first 512 points and MT19937 seed 7.
INPUT = "5ab11091dc19d45cc74b2d2977d07b5ae79117d0ef8083375d7338d7da171a36"
COUNTS = [59, 18, 80, 31, 30, 68, 34, 12, 10, 39, 20, 36, 22, 34, 19]
CHANGES = [512, 14, 1, 1, 0]
GROUPS = {"off": (0, 0), "legacy": (120, 480), "rlar": (60, 480), "new": (15, 495)}
BLOCKS = list(product(("ss", "tl2"), (1, 7), ("tx", "task")))
SEED = 42


def condition(block, variant):
    backend, workers, mode = block
    suffix = {"off": "-all" if backend == "ss" else "-both",
              "new": "", "legacy": "-legacy", "rlar": "-rlar"}
    return dict(app="kmeans", backend=backend, workers=workers, mode=mode,
                engine=backend+suffix[variant], variant=variant)


def schedule():
    rng = Random(SEED)
    plan = []
    for phase, rounds in (("warm", 3), ("measure", 24), ("diagnostic", 1)):
        blocks = [b for b in BLOCKS if phase != "diagnostic" or b[2] == "task"]
        orders = {b: shuffled(rng, permutations(GROUPS)) for b in blocks}
        for rep in range(1, rounds+1):
            for block in shuffled(rng, blocks):
                for pos, variant in enumerate(orders[block][rep-1], 1):
                    plan.append(dict(condition(block, variant), phase=phase, rep=rep,
                                     position=pos, index=len(plan)))
    return plan


def spec(item):
    return dict(app="kmeans", engine=item["engine"], workers=item["workers"],
                mode=item["mode"], smoke=True, audit=True, timeout=300)


def validate(item, row):
    """Check the actual label before using the common grouped-backend checks."""
    case = spec(item)
    require(row["case"] == case, "wrong K-means case")
    variant = item["variant"]
    if variant in ("legacy", "rlar"):
        case["engine"] = item["backend"]
    counts = verify.validate(row | dict(case=case), case, item["phase"] == "diagnostic")
    archive.check_decision(item, row)
    require(row["work_status"] == "complete", "incomplete K-means run")
    require(row["input_sha256"] == INPUT, "different K-means input")
    d, layout, v = row["details"], row["layout"], row["versions"]
    require(d["points"] == 512 and d["clusters"] == 15 and d["counts"] == COUNTS
            and d["iterations"] == len(CHANGES) and d["changes"] == CHANGES
            and d["units"] == d["success"] == 512*len(CHANGES)
            and math.isclose(d["sse"], 3246.3984292006853, rel_tol=1e-14), "K-means result")
    # One claim per non-final chunk. Each worker publishes, reads the change
    # count and fetches 60 aggregates. Only non-final iterations reset state.
    expected = (512 + 170 + 62*item["workers"])*len(CHANGES) + 16*(len(CHANGES)-1)
    require(counts["completed"] == counts["requests"] == expected, "K-means requests")
    require(layout["cells"] == 66033 and layout["reads"] == layout["writes"] == 34
            and layout["context_bytes"] > 0 and not layout["coordinator_bytes"]
            and not layout["issuer_bytes"], "K-means layout")
    require((v["groups"], v["covered"]) == GROUPS[variant]
            and (v["inferred_groups"], v["inferred_cells"]) ==
            GROUPS["new" if variant == "off" else variant], "unexpected VG map")
    return diagnostic(item, row, counts) if row["diagnostic_build"] else None


def diagnostic(item, row, counts):
    data = stats.diagnostics(row)
    ss = item["backend"] == "ss"
    p = item["workers"]
    for w in row["diagnostics"]:
        require("rechecked_versions" in w and "validations" in w and "cas_attempts" in w
                and "clock_cas_attempts" in w and "read_registrations" in w
                and "unlogged_reads" in w, "missing VG diagnostic")
        require(w["rechecked_versions"] <= w["scans"], "rechecks exceed scans")
        require(0 <= w["clock_cas_attempts"] <= w["cas_attempts"]
                and (w["clock_cas_attempts"] == 0 if ss else
                     w["validations"] <= w["clock_cas_attempts"] <= w["attempts"]),
                "clock CAS accounting")
    locks = data["cas_attempts"] - data["clock_cas_attempts"]
    # A contribution changes membership plus all the heads cleared for one
    # cluster. Each claim/publish takes one lock, and advance takes two.
    heads = {"off": 33, "legacy": 9, "rlar": 5, "new": 1}[item["variant"]]
    required = (512*(1+heads) + 170 + p)*len(CHANGES)
    required += (15*heads + 2)*(len(CHANGES)-1)
    updates = counts["completed"] - 61*p*len(CHANGES)
    extra = 34*counts["conflicts"]
    require(required <= locks <= required + (1+heads)*counts["conflicts"], "lock CAS accounting")
    require(data["validations"] >= updates and (ss or data["clock_cas_attempts"]
            <= updates + counts["conflicts"]), "update validations or TL2 reservations")
    # Contributions, claims and publishes always register their distinct
    # reads. Each worker also reads delta and 60 nine-word aggregates.
    logged = (512*34 + 170 + p)*len(CHANGES)
    expected = logged + 541*p*len(CHANGES)
    observed = data["read_registrations"] + data["unlogged_reads"]
    require(logged <= data["read_registrations"] and expected <= observed <= expected + extra
            and (not ss or not data["unlogged_reads"]), "logical read accounting")
    # No transaction starts with two directly addressable reads. SS checks
    # each prior head once per new head. All reads of an update are covered
    # by its locks. TL2 validates each logged read even for grouped locks.
    if ss:
        aggregate = {"off": 9, "legacy": 3, "rlar": 2, "new": 1}[item["variant"]]
        cost = math.comb(heads+1, 2)
        rechecks = (512*cost + 60*p*math.comb(aggregate, 2))*len(CHANGES)
        extra = max(cost, math.comb(aggregate, 2))*counts["conflicts"]
    else:
        rechecks = logged
    require(data["prefetches"] == 0 and data["scans"] > 0
            and rechecks <= data["rechecked_versions"] <= rechecks + extra,
            "revalidation accounting")
    data.update(requests=counts["requests"], conflicts=counts["conflicts"], lock_cas_attempts=locks)
    for key in ("cas_attempts", "clock_cas_attempts", "lock_cas_attempts", "validations"):
        data[key+"_per_attempt"] = data[key]/data["attempts"]
    return data


def summarize(records, sessions=None):
    plan = schedule()
    observations, diagnostics, summaries, comparisons = [], [], [], []
    layouts, measured, medians = {}, defaultdict(dict), defaultdict(dict)
    rejected, used = set(), set()
    index = retries = 0
    for ordinal, rec in enumerate(records):
        item, row = rec["item"], rec["row"]
        require(index < len(plan) and item == plan[index] and rec["ordinal"] == ordinal,
                "missing, duplicate or reordered measurement")
        require(rec["attempt"] == retries+1 <= 4, "unexpected retake")
        require(rec["session"] not in rejected, "missing recalibration")
        if sessions is not None:
            sid = rec["session"]
            require(sid in sessions and sessions[sid]["build"] == kind(item), "wrong clock session")
            used.add(sid)
        detail = validate(item, row)
        engine, mode = item["engine"], item["mode"]
        layout = row["layout"] | row["versions"]
        label = (engine, row["diagnostic_build"])
        require(layouts.setdefault(label, layout) == layout, "changing layout")
        block = (item["backend"], item["workers"], mode)
        variant = item["variant"]
        valid = row["status"] == "complete"
        key = (block, variant)
        times = {}
        if valid:
            require(rec["clock"]["clock_points"] >= 2*(1 + (item["workers"] if mode == "tx" else 0))
                    and rec["clock"]["min_margin_ns"] >= 0, "missing clock evidence")
            if item["phase"] == "diagnostic":
                diagnostics.append(condition(block, variant) | detail)
            else:
                times = stats.pooled([row], mode)
                require(times["median"] > 0, "zero median")
                if item["phase"] == "measure":
                    measured[key][item["rep"]] = row
                    medians[key][item["rep"]] = times["median"]
            index += 1
            retries = 0
        else:
            rejected.add(rec["session"])
            retries += 1
        observations.append(dict(item, ordinal=ordinal, attempt=rec["attempt"], session=rec["session"],
                                 utc=rec["utc"], status=row["status"], excluded=row["clock_error"],
                                 resident_vm_bytes=row["resident_vm_bytes"], **rec["clock"],
                                 **times, **stats.counters([row], engine, mode)))
    require(index == len(plan) and not retries, "incomplete schedule")
    require(sessions is None or used == sessions.keys(), "unreferenced calibration")
    for block in BLOCKS:
        for variant in GROUPS:
            meta = condition(block, variant)
            engine, mode = meta["engine"], meta["mode"]
            key = (block, variant)
            rows = list(measured[key].values())
            layout = layouts[engine, False].copy()
            layout["backend_type"] = layout.pop("backend")
            summaries.append(dict(meta, planned=24, complete=len(rows), warm_complete=3,
                                  input_sha256=INPUT, **stats.pooled(rows, mode),
                                  **stats.counters(rows, engine, mode), **layout))
            if variant == "off":
                continue
            for ref in (("off", "rlar") if variant == "new" else ("off",)):
                source = (block, ref)
                comparisons.append(dict(meta, reference=condition(block, ref)["engine"],
                                        **stats.paired(measured[source], measured[key], mode),
                                        **stats.repetition_ratios(medians[source], medians[key])))
    return {"summary.csv": summaries, "comparisons.csv": comparisons,
            "diagnostics.csv": diagnostics, "observations.csv.gz": observations}


def manifest(binaries):
    require(inputs.digest(inputs.ROOT/SOURCE) == inputs.FILES[SOURCE], "wrong STAMP file")
    builds = {}
    for kind, binary in binaries.items():
        info = audit.identity(kind == "diagnostic", binary)
        require("vg-comparison" in info["features"].splitlines()[0], "wrong binary features")
        for key in ("features", "runtime"):
            tree = info.pop(key)
            info[key+"_sha256"] = sha(tree.encode())
            info[key+"_tree"] = report.package_lines(tree)
        builds[kind] = info
    require(builds["normal"]["revision"] == builds["diagnostic"]["revision"]
            and builds["normal"]["binary"] != builds["diagnostic"]["binary"], "different builds")
    controller = runner.controller()
    controller["bench/paper/vg_rlar.py"] = inputs.digest(Path(__file__))
    controller["bench/paper/report.py"] = inputs.digest(Path(report.__file__))
    return dict(stage="vg-rlar", python=platform.python_version(), builds=builds,
                source=inputs.REVISION, file=SOURCE, file_sha256=inputs.FILES[SOURCE],
                input_sha256=INPUT, controller=controller, cpu=runner.check(),
                schedule_sha256=sha(packed(schedule())), seed=SEED)


def kind(item):
    return "diagnostic" if item["phase"] == "diagnostic" else "normal"


def audit_items(build):
    return {packed(spec(item)): item for item in schedule() if kind(item) == build}


def preflight(build, binary):
    # One independent trace per distinct timed window. Exclude these runs
    # from the measurements and calibrate again before the warm-up.
    items = audit_items(build)
    cases = {key: spec(item) for key, item in items.items()}
    require(len(cases) == (32 if build == "normal" else 16), "missing audit case")
    symbols = audit.inspect_symbols(binary, vg_comparison=True)
    windows = audit.recording_windows(binary, cases, lambda row, case: validate(items[packed(case)], row))
    return dict(symbols=symbols, recording=windows)


def collect(raw, binaries):
    info = manifest(binaries)
    checks = {build: preflight(build, binary) for build, binary in binaries.items()}
    save(raw/"audit.gz", checks)
    save(raw/"manifest.gz", info)
    series = sha(packed(info))
    sid = None
    ordinal = 0
    try:
        for item in schedule():
            binary = binaries[kind(item)]
            for attempt in range(1, 5):
                if sid is not None and data["cause"] != kind(item):
                    runner.finish(raw, sid, data)
                    sid = None
                if sid is None:
                    sid, data = runner.session(raw, binary, series, kind(item))
                require(runner.check() == info["cpu"], "CPU settings changed")
                rec = dict(ordinal=ordinal, attempt=attempt, item=item, session=sid, utc=runner.utc())
                try:
                    row = rec["row"] = runner.execute(binary, spec(item), data)
                    require(row["traces"], "missing calibrated clocks")
                    validate(item, row)
                except Exception as error:
                    save(raw/"failure.gz", rec | dict(error=str(error)))
                    raise
                save(raw/"rounds"/f"{ordinal:06}.gz", rec)
                ordinal += 1
                if row["status"] == "complete":
                    if ordinal % 32 == 0:
                        print(f"{ordinal} executions, {item['phase']} {item['rep']}", flush=True)
                    break
                print(f"clock rejection at {ordinal-1}: {row['clock_error']}", flush=True)
                runner.finish(raw, sid, data)
                sid = None
            else:
                raise ValueError("retake limit")
    finally:
        if sid:
            runner.finish(raw, sid, data)
    require(manifest(binaries) == info, "measurement settings changed")


def reconstruct(raw, binaries):
    info = read(raw/"manifest.gz")
    sessions, records = {}, []
    batch = []
    previous = None
    for ordinal, path in enumerate(archive.journal_files(raw, "rounds")):
        rec = read(path)
        item, row, sid = rec["item"], rec["row"], rec["session"]
        require(path.name == f"{ordinal:06}.gz" and row["traces"], "missing raw evidence")
        binary = binaries[kind(item)]
        if sid != previous:
            if batch:
                archive.replay(binaries[sessions[previous]["build"]], batch)
            require(sid not in sessions and len(sid) == 64 and all(x in "0123456789abcdef" for x in sid),
                    "wrong session")
            session = read(raw/"sessions"/f"{sid}.gz")
            end = read(raw/"end"/f"{sid}.gz")
            require(sha(packed(session)) == sid and session["series"] == sha(packed(info))
                    and session["cause"] == kind(item) and end["after"]["ok"]
                    and session["watchdog"] == end["watchdog"], "session mismatch")
            cal = session["calibration"]
            before = session["before"]
            require([c["cpu"] for c in cal] == [c["cpu"] for c in session["pair_ns"]],
                    "clock cost CPU")
            sessions[sid] = dict(build=kind(item), kernel=before["kernel"], os=before["os"],
                                 microcode=before["microcode"], bios=before["bios"],
                                 mem_total=before["mem_total"],
                                 start_temp_mc=before["tctl_millidegrees_c"],
                                 end_temp_mc=end["after"]["tctl_millidegrees_c"],
                                 start=before["utc"], end=end["after"]["utc"],
                                 clocks=[dict(pair, hz=c["hz"]) for c, pair in
                                         zip(cal, session["pair_ns"], strict=True)])
            previous = sid
        require(sessions[sid]["build"] == kind(item), "changing binary in session")
        if row["status"] == "complete":
            batch.append(packed(archive.evidence(row, cal))+b"\n")
            rec["clock"] = archive.clock_summary(row["traces"], cal)
            if len(batch) == 32:
                archive.replay(binary, batch)
        else:
            archive.confirm_review(binary, rec, cal)
            rec["clock"] = {}
        row["traces"] = []
        records.append(rec)
    if batch:
        archive.replay(binary, batch)
    data = b"".join(packed(rec)+b"\n" for rec in records)
    return info | dict(audit=read(raw/"audit.gz"), sessions=sessions, rounds_sha256=sha(data)), data


def check_environment(info):
    require(info["input_sha256"] == INPUT and info["stage"] == "vg-rlar"
            and info["source"] == inputs.REVISION and info["file"] == SOURCE
            and info["file_sha256"] == inputs.FILES[SOURCE] and info["seed"] == SEED
            and info["schedule_sha256"] == sha(packed(schedule())), "wrong series")
    cpu = info["cpu"]
    require(cpu["ok"] and cpu["affinity"] == [0] and cpu["clocksource"] == "hpet"
            and cpu["online"] == "0,2,4,6,8,10,12,14" and cpu["smt_active"] == "0",
            "unexpected processor settings")
    normal, diagnostic = (info["builds"][k] for k in ("normal", "diagnostic"))
    require(re.fullmatch("[a-f0-9]{40}", normal["revision"])
            and all(normal[k] == diagnostic[k] for k in ("revision", "cargo", "rustc", "lock",
                    "target", "cpu", "profile", "build", "cargo_toml"))
            and normal["binary"] != diagnostic["binary"], "different build settings")
    for build, windows in (("normal", 32), ("diagnostic", 16)):
        bundle = info["builds"][build]
        features = bundle["features_tree"][0].split()[-1].split(",")
        checks = info["audit"][build]
        require("vg-comparison" in features and ("diagnostic" in features) == (build == "diagnostic")
                and checks["recording"]["windows"] == windows and checks["recording"]["lock_rejection"]
                and checks["recording"]["cases"] == sha(b"\n".join(audit_items(build)))
                and checks["symbols"]["entries"]["kmeans"] == 22
                and checks["symbols"]["runtime"] == bundle["runtime_sha256"]
                and checks["symbols"]["map"] == bundle["map"], "wrong binary audit")
    require({s["build"] for s in info["sessions"].values()} == {"normal", "diagnostic"},
            "missing clock sessions")
    for sid, session in info["sessions"].items():
        clocks = session["clocks"]
        require(re.fullmatch("[a-f0-9]{64}", sid)
                and [c["cpu"] for c in clocks] == list(range(0, 16, 2))
                and all(c["hz"] > 0 and c["n"] == 4096 and 0 <= c["min"] <= c["median"] <= c["max"]
                        and c["instant_median"] > 0 for c in clocks), "bad calibration")


def check(out, binaries=None):
    info = json.loads((out/"environment.json").read_bytes())
    data = gzip.decompress((out/"rounds.jsonl.gz").read_bytes())
    require(info["rounds_sha256"] == sha(data), "wrong series")
    check_environment(info)
    if binaries:
        require(all(inputs.digest(path) == info["builds"][key]["binary"]
                    for key, path in binaries.items()), "wrong replay binary")
        require((info, data) == reconstruct(out/"raw", binaries), "different raw evidence")
    tables = summarize(map(json.loads, data.splitlines()), info["sessions"])
    for name, rows in tables.items():
        body = (out/name).read_bytes()
        if name.endswith(".gz"):
            body = gzip.decompress(body)
        require(report.encode(rows) == body, f"recomputation mismatch {name}")


def main():
    cli = argparse.ArgumentParser(allow_abbrev=False, description=__doc__)
    cli.add_argument("action", choices=("run", "check"))
    cli.add_argument("out", type=Path)
    cli.add_argument("--normal", type=Path)
    cli.add_argument("--diagnostic", type=Path)
    args = cli.parse_args()
    binaries = {}
    if args.normal or args.diagnostic or args.action == "run":
        if not (args.normal and args.diagnostic):
            cli.error("specify both --normal and --diagnostic")
        binaries = {k: getattr(args, k).resolve(strict=True) for k in ("normal", "diagnostic")}
    out = args.out
    if args.action == "run":
        with open("target/paper/measurement.lock", "a") as locked:
            fcntl.flock(locked, fcntl.LOCK_EX | fcntl.LOCK_NB)
            out.mkdir(parents=True, exist_ok=False)
            collect(out/"raw", binaries)
        info, data = reconstruct(out/"raw", binaries)
        tables = summarize(map(json.loads, data.splitlines()))
        publish(out/"rounds.jsonl.gz", gzip.compress(data, mtime=0))
        report.export({"environment.json": info, **tables}, out)
        check(out)
    else:
        check(out, binaries)
    print("VG-RLAR comparison verified")


if __name__ == "__main__":
    main()
