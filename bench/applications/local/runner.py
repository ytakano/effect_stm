"""Run one pinned child at a time. Resume only from a verified segment boundary."""
import datetime
import fcntl
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

from ..records import BASE, decode, digest, encode, file_hash, fixed, require, seal, unseal
from ..runner import ROOT, capture, environment, save, source, stop
from . import archive, audit
from .audit import COUNT, EXE, HERE, METER
from .check import check_prefix, check_result, check_row, same, select
from .matrix import AXES, INVARIANTS, LIMITS, jobs, make_plan


def binding():
    receipt = decode(audit.RECEIPT.read_text())
    audit.verify(receipt)
    inputs = [BASE / name for name in ("matrix.py", "runner.py", "records.py")]
    inputs += [HERE / name for name in ("matrix.py", "runner.py", "check.py", "routing_oracle.py",
                                        "archive.py", "__main__.py")]
    inputs += [Path("bench/hx90.py"), Path("bench/hx90_snapshot.py")]
    return dict(sha256=audit.hashes(inputs), audit=receipt, python=sys.version,
                revision=capture("git", "rev-parse", "HEAD"), host=os.uname().nodename,
                flags=dict(profile="release", versions=64, attempts=8))


def argv(spec, count=False):
    args = [str(COUNT if count else EXE)]
    for key in (*AXES, "method", "seed", "initial_seed"):
        args.extend(["--"+key.replace("_", "-"), str(spec[key])])
    args.extend(["--cpus", ",".join(map(str, spec["cpus"]))])
    for flag in ("verify", "diagnostic"):
        if spec[flag]:
            args.append("--"+flag)
    return args


def references(series, fd):
    # Replay each unique input with the fast serial algorithm AND the independent oracle.
    # These processes run before the first measured command. Only semantic evidence survives.
    refs = {}
    for job in series:
        if job["spec"]["method"] == "seq":
            spec = dict(job["spec"], verify=True, diagnostic=False)
            data = decode(subprocess.check_output(argv(spec), pass_fds=(fd,), timeout=LIMITS["seconds"]))
            check_result(spec, data)
            require(data["status"] == "ok", "invalid reference run")
            key = archive.refkey(job)
            require(key not in refs, "duplicate serial comparator")
            refs[key] = select(data, INVARIANTS)
    return seal(dict(cases=refs, jobs=digest(series)))


def plan_run(root, stage, fd):
    require(not root.exists(), "use a new run id")
    before = binding()
    case = root.name
    series = jobs(case, stage)
    env = fixed(environment())
    prior = archive.previous(root, stage, before, env)
    refs = references(series, fd)
    require(before == binding() and fixed(environment()) == env, "host or build changed")
    checks = root/"checks"
    checks.mkdir(parents=True)
    save(checks/"reference.json", refs)
    meta = dict(run=root.parent.name, prior=prior, binding=before, environment=env, ss_variant="baseline",
                reference=file_hash(checks/"reference.json"),
                timer="Instant/hpet and CLOCK_MONOTONIC_RAW/hpet",
                latency="RDTSCP calibrated against HPET",
                memory="RUSAGE_CHILDREN.ru_maxrss KiB, one child",
                created=datetime.datetime.now(datetime.UTC).isoformat())
    (root/"runs.jsonl").touch(exist_ok=False)
    save(root/"manifest.json", seal(make_plan(case, stage, meta)))
    archive.manifest(root)


def measure(plan, i, fd, *, executable=None, meter=METER):
    job = plan["jobs"][i]
    spec = job["spec"]
    row = dict(id=f'{plan["checksum"]}:{i}', job=job, source=[source()])
    require(row["source"] == ["hpet"], "clock changed")
    with tempfile.TemporaryDirectory(dir="target") as directory:
        path = Path(directory).resolve()/"stdout"
        args = argv(spec, plan["stage"] == "counts")
        if executable is not None:
            args[0] = str(executable)
        command = dict(args=args, cpus=spec["cpus"], out=str(path))
        request = encode(dict(commands=[command], limit=LIMITS["address_space_mib"] << 20))
        start = time.monotonic()
        proc = subprocess.Popen([meter], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, start_new_session=True, text=True, pass_fds=(fd,))
        try:
            output, err = proc.communicate(request, timeout=LIMITS["seconds"])
        except BaseException as exc:
            stop(proc)
            if not isinstance(exc, subprocess.TimeoutExpired):
                raise
            row.update(status="timeout", elapsed_s=time.monotonic()-start)
        else:
            raw = path.read_text(errors="replace") if path.is_file() else ""
            try:
                require(not proc.returncode, "supervisor error")
                data = decode(raw)
                row.update(metrics=decode(output), data=data, status=data["status"])
                if err:
                    row["stderr"] = err
            except (KeyError, ValueError, TypeError) as error:
                row.update(status="invalid", reason=str(error), supervisor=output, stdout=raw, stderr=err)
        row["source"].append(source())
    return row


def clocks(rows):
    records = list(archive.clock_input(rows))
    traces = "".join(encode(body)+"\n" for _, body in records)
    verdicts = subprocess.check_output([METER, "verify"], input=traces, text=True).splitlines()
    return seal(dict(evidence={key: decode(line) for (key, _), line in zip(records, verdicts, strict=True)}))


def recover(root, plan):
    """Keep an interrupted suffix out of the analysis, preserving its bytes for diagnosis."""
    checks = root/"checks"
    log = root/"runs.jsonl"
    pending = checks/"pending.json"
    require(not list(checks.glob("counterexample-*")), "counterexample requires a fresh experiment")
    if pending.exists():
        start, offset = archive.segments(root, plan)
        saved = decode(pending.read_text())
        require(saved["manifest"] == plan["checksum"] and saved["first"] <= start, "wrong pending run")
        if start == saved["first"]:
            stem = checks/f"interrupted-{time.time_ns()}"
            refs = archive.check_reference(root, plan)
            paired = {}
            with log.open("r+b") as fp:
                fp.seek(offset)
                for i, line in enumerate(fp, start=start):
                    if not line.endswith(b"\n"):
                        break
                    try:
                        row = unseal(decode(line))
                        checked(plan, i, row, paired, refs)
                    except Exception:
                        save(checks/f"counterexample-{i}.json", dict(raw=line.decode(errors="replace")))
                        raise
                fp.seek(offset)
                with stem.with_suffix(".jsonl").open("xb") as out:
                    shutil.copyfileobj(fp, out)
                fp.truncate(offset)
            pending.replace(stem.with_suffix(".json"))
        else:
            # Last segment was atomically published before the interruption.
            pending.unlink()


def checked(plan, i, row, paired, refs):
    check_row(plan, i, row, paired)
    if row["status"] != "timeout":
        check_prefix(row, refs[archive.refkey(row["job"])])


def segment(root, plan, start, refs, seconds, fd):
    checks = root/"checks"
    meta = plan["metadata"]
    before = environment()
    require(fixed(before) == meta["environment"], "changed system settings")
    pending = checks/"pending.json"
    header = dict(manifest=plan["checksum"], first=start, before=before)
    save(pending, header)
    began = time.monotonic()
    sha = hashlib.sha256()
    paired = {}
    with (root/"runs.jsonl").open("ab") as log:
        for i in range(start, plan["count"]):
            row = measure(plan, i, fd)
            line = (encode(seal(row))+"\n").encode()
            log.write(line)
            log.flush()
            sha.update(line)
            try:
                checked(plan, i, row, paired, refs)
            except Exception:
                save(checks/f"counterexample-{i}.json", row)
                raise
            end = i + 1
            if archive.at_boundary(plan, end) and time.monotonic()-began >= seconds:
                break
        os.fsync(log.fileno())
    after = environment()
    if fixed(after) != meta["environment"] or meta["binding"] != binding():
        save(checks/f"counterexample-environment-{start}.json", after)
        raise ValueError("environment or build changed")
    tmp = root/"segment.tmp"
    tmp.write_text(encode(seal(dict(header, end=end, rows=sha.hexdigest(), after=after)))+"\n")
    tmp.replace(checks/f"segment-{start:06}.json")
    pending.unlink()
    print(f"{root}  {end}/{plan['count']}  {time.monotonic()-began:.1f}s", flush=True)
    return end


def collect(root, stage, fd, seconds=60, once=False):
    require(seconds > 0 and os.sched_getaffinity(0) == {0}, "use control CPU 0 and a positive segment")
    if not root.exists():
        plan_run(root, stage, fd)
    plan = archive.manifest(root)
    checks = root/"checks"
    require(plan["stage"] == stage and plan["metadata"]["binding"] == binding(), "build or stage changed")
    if (checks/"final.json").exists():
        archive.read(root)
        return True
    recover(root, plan)
    plan, previous = archive.read(root, partial=True)
    refs = archive.check_reference(root, plan)
    start = len(previous)
    while start < plan["count"]:
        require(shutil.disk_usage(root).free > 2 << 30, "less than 2 GiB free")
        start = segment(root, plan, start, refs, seconds, fd)
        if once and start < plan["count"]:
            return False
    plan, rows = archive.read(root, partial=True)
    if stage == "diagnostic":
        path = checks/"clocks.json"
        evidence = clocks(rows)
        if path.exists():
            same(decode(path.read_text()), evidence, "clock verdicts changed")
        else:
            save(path, evidence)
        archive.check_clocks(root, rows)
    save(checks/"final.json", seal(archive.finish(plan, root)))
    archive.read(root)
    return True


def run(root, stage, seconds, once):
    ROOT.mkdir(parents=True, exist_ok=True)
    with (ROOT/".measurement.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return collect(root, stage, lock.fileno(), seconds, once)
