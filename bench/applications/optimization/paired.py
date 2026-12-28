"""Collect and replay adjacent pairs on HX90, one block of identical inputs at a time."""
import argparse
import fcntl
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import time

from bench.stamp.schedule import READ_FEATURES, READ_OPTIONS
from ..local import audit, check, matrix, runner
from ..records import BASE, decode, encode, file_hash, fixed, require, seal, unseal
from ..runner import ROOT, environment, save
from . import build

VARIANTS = ("baseline", "reread", "index")
COMPARISONS = ("aa", "reread", "index")
SHORT_COMPARISONS = (*COMPARISONS, *READ_FEATURES)
PREPARE = ("smoke", "verify", "counts", "pilot")
MEASURE = ("short", "full", "diagnostic")
SEEDS = dict(full=5003, diagnostic=6007)
ENGINES = {"ss": "ss-stm-64", "ss-grouped": "ss-stm-grouped-64"}
WORK = ("read8", "private-inc", "hot-inc")
CALLS = 200_000


def order(comparison, flip):
    if comparison == "prepare":
        sides = [(name, name) for name in VARIANTS]
    else:
        sides = [("left", "baseline"), ("right", "baseline" if comparison == "aa" else comparison)]
    return sides[::-1] if flip else sides


def schedule(comparison, pairs):
    """Prefixes are invariant under extending the experiment from 12 pairs to 24."""
    require(comparison in ("prepare", *SHORT_COMPARISONS) and pairs in (12, 24), "unknown plan")
    prepare = comparison == "prepare"
    stages = ("short",) if comparison in READ_FEATURES else MEASURE
    for stage in PREPARE if prepare else stages:
        for rep in range(len(matrix.TRIALS[stage]) if prepare else pairs):
            if stage == "short":
                jobs = []
                for name in WORK:
                    for n in (1, 7):
                        for engine in ENGINES:
                            for mode in ("none", "all"):
                                spec = dict(work=name, workers=n, engine=engine, mode=mode)
                                for side, variant in order(comparison, (rep + len(jobs)//2) % 2):
                                    jobs.append(dict(rep=rep, side=side, variant=variant, spec=spec))
                yield f"{stage}-{rep:02}", seal(dict(comparison=comparison, stage=stage, rep=rep, jobs=jobs))
                continue
            seed = matrix.TRIALS[stage][rep] if prepare else SEEDS[stage] + rep
            for case in matrix.CASES:
                full = stage in ("full", "pilot")
                rounds = matrix.ROUNDS[case] if full else 1 if stage == "smoke" else 2
                options = matrix.variants(case, stage)
                for index, instance in enumerate(matrix.instances(case, stage)):
                    shift = (index + rep // 2) % len(options)
                    rotated = options[shift:] + options[:shift]
                    if rep % 2:
                        rotated.reverse()
                    jobs = []
                    for method, n in rotated:
                        spec = dict(**instance, rounds=rounds, seed=seed, initial_seed=100_000+seed,
                                    method=method, cpus=matrix.CPUS[:n], workers=n,
                                    verify=stage in ("smoke", "verify", "counts"),
                                    diagnostic=stage == "diagnostic")
                        # The parity must depend on the condition, not its position after rotation.
                        flip = (index + options.index((method, n)) + rep) % 2
                        for side, variant in order(comparison, flip):
                            jobs.append(dict(index=index, rep=rep, side=side, variant=variant, spec=spec))
                    yield f"{stage}-{rep:02}-{case}-{index:02}", seal(dict(
                        comparison=comparison, case=case, stage=stage, rep=rep, limits=matrix.LIMITS, jobs=jobs))


def binding(root):
    files = [BASE / f"{s}.py" for s in ("runner", "records", "matrix")]
    files += [BASE/"local"/f"{s}.py" for s in ("matrix", "runner", "check", "routing_oracle")]
    files += [Path("bench/hx90.py"), Path("bench/hx90_snapshot.py"), build.HERE/"paired.py",
              build.HERE/"protocol.md", build.HERE/"selection.md"]
    return dict(scripts=audit.hashes(files), python=sys.version, host=os.uname().nodename,
                binaries=build.binaries(root, VARIANTS))


def manifest(root, comparison, create=False):
    directory = root/"local"/comparison
    require(not list((root/"local").glob("*/fatal-*.json")), "correctness failure in this experiment")
    config = dict(schema=1, comparison=comparison, run=root.name, binding=binding(root),
                  plan={name: plan["checksum"] for name, plan in schedule(comparison, 24)})
    if comparison != "prepare":
        config["preparation"] = file_hash(root/"local/prepare/complete.json")
    path = directory/"manifest.json"
    if create and not path.exists():
        directory.mkdir(parents=True)
        save(path, seal(dict(config, environment=fixed(environment()))))
    box = decode(path.read_bytes())
    actual = unseal(box)
    env = actual.pop("environment")
    require(actual == config, "schedule, executable or sources differ")
    return box["checksum"], env


def reference_spec(plan):
    return dict(plan["jobs"][0]["spec"], verify=True, diagnostic=False, method="seq",
                workers=1, cpus=matrix.CPUS[:1])


def reference(root, plan, fd):
    cmd = runner.argv(reference_spec(plan))
    cmd[0] = root/"bin/baseline/local-search"
    result = subprocess.run(cmd, capture_output=True, text=True, pass_fds=(fd,),
                            timeout=matrix.LIMITS["seconds"])
    return dict(code=result.returncode, stdout=result.stdout, error=result.stderr)


def check_reference(plan, record):
    require(not record["code"] and not record["error"], "independent serial execution failed")
    data = decode(record["stdout"])
    check.check_result(reference_spec(plan), data, expected_variant="baseline")
    require(data["status"] == "ok", "invalid serial result")
    return check.select(data, matrix.INVARIANTS)


def short(root, plan, i, fd):
    job = plan["jobs"][i]
    s = job["spec"]
    cmd = [root/"bin"/job["variant"]/"ss_search", "short", s["work"], str(s["workers"]), s["engine"], s["mode"]]
    start = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
    result = subprocess.run(cmd, capture_output=True, text=True, pass_fds=(fd,),
                            timeout=matrix.LIMITS["seconds"])
    return dict(job=job, id=f'{plan["checksum"]}:{i}', code=result.returncode,
                start=start, end=time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW),
                data=decode(result.stdout) if result.stdout else {}, error=result.stderr)


def check_options(data, variant):
    expected = matrix.SS_VARIANTS["baseline" if variant in READ_FEATURES else variant]
    require((data["reread"], data["index"]) == expected and
            all(data.get(name) is (name in READ_OPTIONS.get(variant, ())) for name in READ_FEATURES),
            "wrong SS read options")


def check_short(plan, i, row):
    job = plan["jobs"][i]
    s, d = job["spec"], row["data"]
    require(row["id"] == f'{plan["checksum"]}:{i}' and row["job"] == job, "wrong short trial")
    if not d:
        require(row["code"] == 1 and row["error"].startswith(
                ("Error: short setup: uncheckable:", "Error: short setup: inconsistent:",
                 "Error: short setup: reference:")), "short startup error: "+row["error"][:256])
        return False
    require(d["engine"] == ENGINES[s["engine"]] and d["work"] == s["work"]
            and d["workers"] == s["workers"] and d["latency"] is (s["mode"] == "all"), "wrong short build")
    check_options(d, job["variant"])
    workers = d["records"]
    n = s["workers"]
    require(len(workers) == n and d["calls"] == n * CALLS and d["done"] == sum(w["done"] for w in workers),
            "short trial totals")
    values = list(range(1024)) if s["work"] == "read8" else [0] * 1024
    for worker, w in enumerate(workers):
        require(w["cpu"] == matrix.CPUS[worker] and row["start"] <= w["start"] < w["end"] <= row["end"],
                "foreign short trial")
        require(0 <= w["done"] <= CALLS and w["attempts"] == w["done"] + w["conflicts"] <= 8*CALLS
                and w["conflicts"] >= 8*(CALLS-w["done"]), "short attempt accounting")
        if s["work"] != "hot-inc" or n == 1:
            require(w["done"] == CALLS and not w["conflicts"], "unexpected short conflict")
        if s["work"] != "read8":
            values[0 if s["work"] == "hot-inc" else worker*16] += w["done"]
    require(d["final_values"] == values, "wrong final shared values")
    require(d["elapsed_ns"] == max(w["end"] for w in workers) - min(w["start"] for w in workers)
            and (d["p99_ns"] is not None) == d["latency"], "wrong short timings")
    if row["code"] == 0:
        require(not row["error"], "unexpected short stderr")
        return True
    require(row["code"] == 1 and row["error"].startswith(("Error: uncheckable:", "Error: reference:",
                                                        "Error: inconsistent:")), "short transaction error")
    return False


def run_row(root, plan, i, fd):
    if plan["stage"] == "short":
        return short(root, plan, i, fd)
    name = "local-counts" if plan["stage"] == "counts" else "local-search"
    exe = root/"bin"/plan["jobs"][i]["variant"]/name
    return runner.measure(plan, i, fd, executable=exe, meter=root/"bin/app-measure")


def checked(plan, i, row, evidence, ref):
    if plan["stage"] == "short":
        return check_short(plan, i, row), row["start"], row["end"]
    check.check_row(plan, i, row, evidence, expected_variant=plan["jobs"][i]["variant"])
    require(row["status"] not in ("timeout", "capacity"), "timeout or capacity failure")
    check.check_prefix(row, ref)
    m = row["metrics"]
    return row["data"].get("clock_ok", True), m["start_raw_ns"], m["end_raw_ns"]


def verify_clocks(root, plan, rows):
    if plan["stage"] == "short":
        for variant in {j["variant"] for j in plan["jobs"]}:
            samples = [encode(r["data"]) for r in rows if r["job"]["variant"] == variant]
            checked = subprocess.check_output([root/"bin"/variant/"ss_search", "verify"],
                                              input="\n".join(samples)+"\n", text=True)
            require(checked.splitlines() == ["ok"]*len(samples), "invalid short traces")
    elif plan["stage"] == "diagnostic":
        records = [encode(check.select(r["data"], ("cpus", "clocks"))) for r in rows]
        checked = subprocess.check_output([root/"bin/app-measure", "verify"],
                                          input="\n".join(records)+"\n", text=True)
        for row, line in zip(rows, checked.splitlines(), strict=True):
            require(decode(line) == {"samples": row["data"]["requests"]}, "bad independent clock replay")


def walk(root, plan, exchange, start, collect):
    """Read or acquire one block using the identical validation and retry state machine."""
    ref = None
    if plan["stage"] != "short":
        ref = check_reference(plan, exchange(None))
    width = len(order(plan["comparison"], False))
    evidence = {}
    rows = []
    retried = 0
    end = start
    for first in range(0, len(plan["jobs"]), width):
        while True:
            group = []
            valid = True
            for i in range(first, first+width):
                row = exchange(i)
                ok, left, right = checked(plan, i, row, evidence, ref)
                require(end <= left < right, "overlapping or reordered trials")
                end, valid = right, valid and ok
                group.append(row)
            if valid:
                rows.extend(group)
                break
            retried += 1
            require(retried <= 8, "too many clock failures in a block")
    if collect:
        verify_clocks(root, plan, rows)
    return rows, retried, end


def now():
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)


def collect_block(root, path, plan, tag, settings, fd):
    before = environment()
    require(fixed(before) == settings, "before HX90 settings differ")
    pending = path.with_suffix(".pending")
    fields = dict(plan=plan["checksum"], manifest=tag, before=before, start=now())
    sha = hashlib.sha256()
    after = None
    try:
        with pending.open("xb") as out:
            def store(record):
                line = (encode(record)+"\n").encode()
                sha.update(line)
                out.write(line)
                out.flush()

            def exchange(i):
                row = reference(root, plan, fd) if i is None else run_row(root, plan, i, fd)
                store(row)
                return row

            store(fields)
            rows, retries, last = walk(root, plan, exchange, fields["start"], True)
            after = environment()
            require(fixed(after) == settings, "after HX90 settings differ")
            end = now()
            require(last <= end, "bad wall interval")
            store(dict(after=after, checksum=sha.hexdigest(), end=end, retries=retries))
            os.fsync(out.fileno())
        pending.replace(path)
    except Exception as exc:
        failure = dict(plan=plan["checksum"], error=repr(exc), before=before)
        try:
            failure["after"] = after if after is not None else environment()
        except Exception as snapshot_error:
            failure["snapshot_error"] = repr(snapshot_error)
        save(path.parent/("fatal-"+path.stem+".json"), seal(failure))
        raise
    return len(rows), retries, end


def replay_block(root, path, plan, tag, settings, clocks=True, partial=False):
    with path.open("rb") as fp:
        sha = hashlib.sha256()

        def exchange(_):
            line = fp.readline()
            if partial and not line.endswith(b"\n"):
                raise EOFError
            require(line.endswith(b"\n"), "missing or truncated row")
            sha.update(line)
            return decode(line)

        try:
            header = exchange(None)
            require(header["plan"] == plan["checksum"] and header["manifest"] == tag
                    and fixed(header["before"]) == settings, "wrong block or initial settings")
            rows, retries, last = walk(root, plan, exchange, header["start"], clocks)
        except EOFError:
            if partial:
                return None
            raise
        trailer = fp.readline()
        if partial and not trailer.endswith(b"\n"):
            return None
        end = decode(trailer)
        require(end["checksum"] == sha.hexdigest() and end["retries"] == retries and not fp.read(1)
                and fixed(end["after"]) == settings and end["end"] >= last, "invalid closing evidence")
        return rows, retries, header["start"], end["end"]


def receipt(directory, comparison, pairs, tag):
    files = {name+".jsonl": file_hash(directory/(name+".jsonl")) for name, _ in schedule(comparison, pairs)}
    return dict(manifest=tag, pairs=None if comparison == "prepare" else pairs, blocks=files)


def closing(directory, comparison, pairs):
    return directory/("complete.json" if comparison == "prepare" else f"complete-{pairs}.json")


def replay(root, comparison, pairs, clocks=True):
    directory = root/"local"/comparison
    tag, settings = manifest(root, comparison)
    proof = unseal(decode(closing(directory, comparison, pairs).read_bytes()))
    require(proof == receipt(directory, comparison, pairs, tag), "different block hashes or count")
    require(not list(directory.glob("*.pending")), "unfinished measurements")
    allowed = proof["blocks"]
    if comparison == "aa" and pairs == 24:
        first = unseal(decode(closing(directory, comparison, 12).read_bytes()))
        require(first == receipt(directory, comparison, 12, tag), "changed initial precision sample")
    extension = closing(directory, comparison, 24)
    if comparison != "prepare" and pairs == 12 and extension.exists():
        full = unseal(decode(extension.read_bytes()))
        require(full == receipt(directory, comparison, 24, tag), "invalid extended comparison")
        allowed = full["blocks"]
    require(set(allowed) == {p.name for p in directory.glob("*.jsonl")}, "extra blocks")
    previous = {}
    intervals = []
    for name, plan in schedule(comparison, pairs):
        rows, retries, start, end = replay_block(root, directory/(name+".jsonl"), plan, tag, settings, clocks)
        key = plan["stage"]
        require(start >= previous.get(key, 0), "overlapping measurements")
        previous[key] = end
        intervals.append((start, end))
        yield plan, rows, retries
    intervals.sort()
    require(all(a[1] <= b[0] for a, b in zip(intervals, intervals[1:])), "concurrent measurements")


def measure(root, comparison, pairs, fd):
    directory = root/"local"/comparison
    build.freeze(root)
    if comparison == "aa" and pairs == 24:
        require(closing(directory, comparison, 12).exists(), "start with the initial 12 pairs")
    tag, settings = manifest(root, comparison, True)
    if comparison != "prepare":
        prep = root/"local/prepare"
        previous, initial = manifest(root, "prepare")
        require(initial == settings and unseal(decode((prep/"complete.json").read_bytes())) ==
                receipt(prep, "prepare", 12, previous), "different preparation or environment")
    end = closing(directory, comparison, pairs)
    if end.exists():
        require(unseal(decode(end.read_bytes())) == receipt(directory, comparison, pairs, tag), "archive changed")
        return
    if comparison != "prepare" and pairs == 24 and closing(directory, comparison, 12).exists():
        first = unseal(decode(closing(directory, comparison, 12).read_bytes()))
        require(first == receipt(directory, comparison, 12, tag), "original 12 pairs changed")
    count = 0
    for name, plan in schedule(comparison, pairs):
        path = directory/(name+".jsonl")
        pending = path.with_suffix(".pending")
        if pending.exists():
            require(not path.exists(), "duplicate partial block")
            # Preserve interrupted data. Reuse a block only after a valid closing snapshot.
            if replay_block(root, pending, plan, tag, settings, partial=True):
                pending.replace(path)
            else:
                pending.replace(directory/f"interrupted-{name}-{time.time_ns()}.raw")
        if path.exists():
            rows, _, _, _ = replay_block(root, path, plan, tag, settings)
            count += len(rows)
            continue
        n, retries, _ = collect_block(root, path, plan, tag, settings, fd)
        count += n
        print(comparison, name, count, f"clock_retries={retries}", flush=True)
    require((tag, settings) == manifest(root, comparison) and fixed(environment()) == settings,
            "host or binary changed")
    build.freeze(root)
    save(end, seal(receipt(directory, comparison, pairs, tag)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("run", "verify"))
    parser.add_argument("root", type=Path)
    parser.add_argument("comparison", choices=("prepare", *COMPARISONS))
    parser.add_argument("--pairs", choices=(12, 24), default=12, type=int)
    args = parser.parse_args()
    if args.action == "run":
        require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
        ROOT.mkdir(exist_ok=True, parents=True)
        with (ROOT/".measurement.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            measure(args.root, args.comparison, args.pairs, lock.fileno())
    else:
        print("verified", sum(len(rows) for _, rows, _ in replay(args.root, args.comparison, args.pairs)))


if __name__ == "__main__":
    main()
