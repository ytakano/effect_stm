"""Freeze, run, check and replay the application benchmarks from the project root."""
import argparse
import datetime
from contextlib import nullcontext
import fcntl
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time

from bench.hx90_snapshot import snapshot
from . import remesh
from .memory import GroupSampler
from .matrix import SEEDS, TARGETS, commands
from .records import (BASE, BINS, COMPLETE, METER, check_row, decode, encode,
                      environments, file_hash, fixed, freeze, read, require, seal)

SYS = Path("/sys/devices/system/clocksource/clocksource0")
ROOT = Path("results/applications")


def capture(*args):
    return subprocess.check_output(args, text=True).strip()


def source():
    return (SYS / "current_clocksource").read_text().strip()


def environment():
    data = snapshot(clocksource="hpet")
    data["boot"] = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
    data["available"] = (SYS / "available_clocksource").read_text().split()
    data["journal"] = capture(
        "journalctl", "--boot", "--dmesg", "--quiet", "--no-pager", "--output=short-monotonic",
        "--grep=clocksource|[Tt][Ss][Cc].*unstable", "--lines=256", "--reverse").splitlines()
    require(len(data["journal"]) < 256 and "hpet" in data["available"], "clock evidence incomplete")
    for line in data["journal"]:
        if "clocksource: Switched to clocksource " in line:
            require(line.endswith(" hpet"), "unexpected clock switch")
            break
        require(not any(w in line.lower() for w in ("unstable", "skew", "watchdog")), "clock warning")
    else:
        raise ValueError("missing HPET switch")
    return data


def binding(target):
    crate = {"external": "graph", "remesh":"honeycomb"}.get(target, target)
    programs = [METER, BINS[crate]]
    inputs = [BASE / name for name in ("matrix.py", "runner.py", "records.py", "memory.py", "campaign.py")]
    inputs.extend([Path("bench/hx90.py"), Path("bench/hx90_snapshot.py")])
    for name in ("instruments", crate):
        inputs.extend([BASE / name / "Cargo.lock", BASE / name / "Cargo.toml"])
        inputs.extend((BASE / name / "src").rglob("*.rs"))
    if target == "remesh":
        require(file_hash(remesh.INPUT) == remesh.INPUT_SHA, "upstream input changed")
        programs.append(remesh.EXE)
        inputs += [remesh.INPUT, BASE/"remesh.py", *sorted(p for p in (remesh.HOME/"integration").glob("*") if p.is_file())]
    if target == "external":
        programs.extend([Path(sys.executable), Path("target/g3/Kappapp/resources/bin/KaSim"),
                         Path("target/g3/mod-env/bin/python"), Path("target/g3/mod-env/lib/libmod.so"),
                         Path("target/g3/mod-env/lib/mod/libpymod.so")])
        inputs.extend((BASE / "external").glob("*.py"))
        inputs.append(BASE / "external/linux-64.lock")
    for p in Path("crates").glob("*/src"):
        inputs.extend(p.rglob("*.rs"))
        inputs.append(p.parent / "Cargo.toml")
    inputs.extend([Path("Cargo.toml"), BASE/"build.sh"])
    return dict(sha256={str(p): file_hash(p) for p in sorted(programs+inputs)},
                rustc=capture("rustc", "+stable", "-Vv"), python=sys.version,
                revision=capture("git", "rev-parse", "HEAD"),
                changes=capture("git", "status", "--short", "--untracked-files=all",
                                "--", *sorted(inputs)),
                flags={"RUSTFLAGS": os.getenv("RUSTFLAGS"), "profile": "release",
                       "versions": 64, "attempts": 8}, host=os.uname().nodename)


def save(path, data):
    with path.open("x") as fp:
        fp.write(encode(data)+"\n")


def plan_run(root, target, stage, batch, eligibility=None):
    meta = dict(environment=fixed(environment()), binding=binding(target), run=root.parent.name,
                created=datetime.datetime.now(datetime.UTC).isoformat(),
                timer="CLOCK_MONOTONIC_RAW/hpet", latency="calibrated RDTSCP/hpet",
                memory="Linux RUSAGE_CHILDREN.ru_maxrss (largest individual RSS in KiB)",
                rng="see case, seed and initial_seed in jobs", address_limit="RLIMIT_AS per process")
    eligible = []
    if eligibility:
        require(target == "external", "unrelated eligibility evidence")
        require(eligibility.name == "eligibility.json", "wrong eligibility path")
        eligible = decode(eligibility.read_text())["eligible"]
        meta["eligibility"] = file_hash(eligibility)
        replay = eligibility.parent/"checks/replay.json"
        subprocess.run(["target/g3/mod-env/bin/python", "-B", BASE/"external/replay.py",
                        eligibility.parent, "--graph", BINS["graph"], "--out", replay, "--verify"], check=True)
        require(decode(replay.read_text())["binding"]["artifacts"]["eligibility.json"] ==
                meta["eligibility"] == file_hash(eligibility), "eligibility differs from verified evidence")
        meta["replay"] = file_hash(replay)
    plan = freeze(target, stage, batch, eligible, meta)
    root.mkdir(parents=True)
    (root / "checks").mkdir()
    if eligibility:
        shutil.copyfile(eligibility, root / "checks/eligibility.json")
        shutil.copyfile(replay, root / "checks/replay.json")
    save(root / "manifest.json", plan)
    print(root, plan["checksum"], plan["count"], flush=True)


def argv(spec, stage):
    if spec["case"] == "remesh":
        return [str(remesh.EXE.resolve()), str(remesh.INPUT.resolve()), *remesh.ARGS]
    if spec["method"] in ("kasim", "mod"):
        args = [sys.executable, "-B", str(BASE / "external/run.py")]
    else:
        args = [str(BINS["honeycomb" if spec["case"] in ("h1", "h2") else "graph"])]
    for key, value in sorted(spec.items()):
        arg = ",".join(map(str, value)) if key == "cpus" else str(value)
        args.extend(("--"+key.replace("_", "-"), arg))
    if stage == "diagnostic":
        args.append("--diagnostic")
    if stage == "verify" and spec["case"] not in ("h1", "h2"):
        args.append("--verify")
    return args


def measure(plan, number):
    job = plan["jobs"][number]
    row = dict(id=f'{plan["checksum"]}:{number}', job=job, source=[source()])
    require(row["source"] == ["hpet"], "clocksource changed before startup")
    limits = plan["limits"]
    with tempfile.TemporaryDirectory(dir="target") as temp:
        items = [dict(args=argv(spec, plan["stage"]), cpus=spec["cpus"], out=str(Path(temp).resolve()/str(i)))
                 for i, spec in enumerate(commands(job))]
        request = encode(dict(commands=items, limit=limits["address_space_mib"] << 20))
        begin = time.monotonic()
        options = {}
        if plan["target"] == "remesh":
            env = dict(os.environ, RAYON_NUM_THREADS="1")
            env.pop("HONEYCOMB_SWAP", None)
            env.pop("HONEYCOMB_ANCHORS", None)
            if job["spec"]["method"] != "upstream":
                env["HONEYCOMB_SWAP"] = job["spec"]["method"]
            options.update(env=env, cwd=temp)
        proc = subprocess.Popen([METER.resolve()], **options, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, start_new_session=True, text=True)
        try:
            sampler = GroupSampler(proc.pid) if plan["stage"] == "memory" else None
            with sampler or nullcontext():
                out, err = proc.communicate(request, timeout=limits["seconds"])
            if sampler:
                row["group_rss"] = sampler.result()
        except BaseException as e:
            stop(proc)
            if not isinstance(e, subprocess.TimeoutExpired):
                raise
            row.update(status="timeout", elapsed_s=time.monotonic()-begin)
        else:
            if proc.returncode:
                stop(proc)
                row.update(status="invalid", supervisor=out, error=err)
            else:
                raw = [Path(x["out"]).read_text() for x in items]
                try:
                    if plan["target"] == "remesh":
                        results = [remesh.collect(job["spec"], raw[0], err, Path(temp))]
                    else:
                        results = list(map(decode, raw))
                    reason = next((d["status"] for d in results if d["status"] != "ok"), "ok")
                    row.update(metrics=decode(out), results=results, status=reason)
                    if err:
                        row["stderr"] = err
                except (ValueError, KeyError, TypeError, OSError, IndexError) as exc:
                    row.update(status="invalid", supervisor=out, error=err, stdout=raw, reason=str(exc))
        row["source"].append(source())
    return row


def stop(proc):
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.communicate()


def clocks(rows):
    selected = [(r["id"], r["results"][0]) for r in rows if r["status"] in COMPLETE or r["status"] == "retry_limit"]
    data = "".join(encode(dict(cpus=d["cpus"], clocks=d["clocks"]))+"\n" for _, d in selected)
    lines = subprocess.check_output([METER, "verify"], input=data, text=True).splitlines()
    return {rid: decode(line) for (rid, _), line in zip(selected, lines, strict=True)}


def resume_index(rows, jobs):
    length = len(rows)
    if 0 < length < len(jobs):
        next_job = jobs[length]
        while length and all(jobs[length-1][k] == next_job[k] for k in ("index", "rep")):
            length -= 1
    return length


def run(root, segment_seconds=None):
    require(segment_seconds is None or segment_seconds > 0, "segment must be positive")
    with (ROOT / ".measurement.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return collect(root, segment_seconds)


def collect(root, segment_seconds=None):
    checks = root / "checks"
    require(not (checks / "final.json").exists(), "already complete")
    plan, rows = read(root, partial=True)
    meta = plan["metadata"]
    environments(checks, [p.name for p in checks.iterdir()], meta["environment"], required=bool(rows))
    require(meta["binding"] == binding(plan["target"]), "source, revision or executable changed")
    if plan["target"] == "external":
        require(meta["eligibility"] == file_hash(checks / "eligibility.json") and
                meta["replay"] == file_hash(checks / "replay.json"), "changed eligibility")
    require(shutil.disk_usage(root).free > (2 << 30), "less than 2 GiB of free space")
    stamp = time.time_ns()
    before = environment()
    save(checks / f"before-{stamp}.json", before)
    require(fixed(before) == meta["environment"], "host changed since planning")
    start = resume_index(rows, plan["jobs"])
    path = root / "runs.jsonl"
    if start != len(rows):
        shutil.copyfile(path, checks / f"interrupted-{stamp}.jsonl")
        tmp = root / f"resume-{stamp}.jsonl"
        with tmp.open("x") as fp:
            for row in rows[:start]:
                fp.write(encode(seal(row))+"\n")
        tmp.replace(path)
    print(root, start, "/", plan["count"], flush=True)
    seen = {}
    end = start
    began = time.monotonic()
    try:
        with path.open("ab") as log:
            for i in range(start, plan["count"]):
                job = plan["jobs"][i]
                if i == start or resume_index_at_boundary(plan["jobs"], i):
                    seen = {}
                row = measure(plan, i)
                log.write((encode(seal(row))+"\n").encode())
                log.flush()
                try:
                    check_row(plan, i, row, seen)
                except Exception:
                    save(checks / f"counterexample-{i}.json", row)
                    raise
                if (i+1) % 100 == 0:
                    print(root, i+1, "/", plan["count"], flush=True)
                end = i+1
                if (segment_seconds is not None and end < plan["count"]
                        and resume_index_at_boundary(plan["jobs"], end)
                        and time.monotonic()-began >= segment_seconds):
                    break
    finally:
        after = environment()
        save(checks / f"after-{stamp}.json", after)
    require(fixed(after) == meta["environment"], "environment drift")
    require(meta["binding"] == binding(plan["target"]), "implementation changed")
    plan, rows = read(root, partial=True)
    require(len(rows) == end, "progress mismatch")
    save(checks / f"segment-{stamp}.json", dict(first=start, end=end, seconds=segment_seconds,
                                               manifest=plan["checksum"], prefix=file_hash(path)))
    if end < plan["count"]:
        print(root, end, "/", plan["count"], "paused after complete group", flush=True)
        return False
    if plan["stage"] == "diagnostic":
        save(checks / "clocks.json", clocks(rows))
    if plan["target"] == "graph":
        transitions = decode(capture(BINS["graph"], "--transitions"))
        require(transitions["states"] == len(transitions["rows"]) == 96, "G1 state count")
        save(checks / "transitions.json", transitions)
    final = seal(dict(manifest=plan["checksum"], runs=file_hash(path),
                      checks={p.name: file_hash(p) for p in checks.iterdir()}))
    save(checks / "final.json", final)
    verify(root)
    return True


def resume_index_at_boundary(jobs, i):
    return any(jobs[i-1][k] != jobs[i][k] for k in ("index", "rep"))


def verify(root):
    plan, rows = read(root)
    if plan["stage"] == "diagnostic":
        evidence = clocks(rows)
        require(evidence == decode((root / "checks/clocks.json").read_text()), "clock replay mismatch")
        print("clock rejections", sum("error" in d for d in evidence.values()))
    print(root, len(rows), "verified", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    cmd = parser.add_subparsers(dest="action", required=True)
    p = cmd.add_parser("plan")
    p.add_argument("run_id")
    p.add_argument("target", choices=TARGETS)
    p.add_argument("stage", choices=SEEDS)
    p.add_argument("--batch", type=int, default=1024)
    p.add_argument("--eligibility", type=Path)
    for name in ("run", "verify", "summarize"):
        p = cmd.add_parser(name)
        p.add_argument("root", type=Path)
        if name == "run":
            p.add_argument("--segment-seconds", type=int,
                           help="pause after a complete comparison group, with exit code 75")
        if name == "summarize":
            p.add_argument("--out", type=Path)
    args = parser.parse_args()
    if args.action == "plan":
        require(Path(args.run_id).name == args.run_id and args.run_id not in ("", ".", ".."),
                "invalid run id")
        plan_run(ROOT / args.run_id / args.target, args.target, args.stage, args.batch, args.eligibility)
    elif args.action == "run":
        if not run(args.root, args.segment_seconds):
            raise SystemExit(75)
    elif args.action == "verify":
        verify(args.root)
    else:
        from .report import summarize
        summarize(args.root, args.out or args.root)


if __name__ == "__main__":
    main()
