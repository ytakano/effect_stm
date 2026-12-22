"""Plan and replay D5 and WM3 groups from the repository root (Python 3.11+)."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile

if __package__:
    from . import comparison_stats
else:
    import comparison_stats

HERE = Path(__file__).resolve().parent
PRIMARY = {"global": "global-try", "tl2": "tl2-bounded", "norec": "norec-bounded"}
BACKENDS = {**PRIMARY, "dctl": "dctl-bounded", "dcotl": "dcotl-bounded",
            "2plsf-release": "2plsf-bounded", "multiverse": "multiverse-bounded"}
STANDARD = ("read8", "private-inc", "hot-inc", "transfer", "mixed")
EXTENDED = ("bit-flip", "ring", "array-sum8", "list8")
MANAGEMENT = ("grow", "cancel")
MODES = ("throughput", "latency", "diagnostic")
READ_ONLY = ("sum", "read8", "array-sum8")


def require(value, message):
    if not value:
        raise ValueError(message)


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def digest(value):
    return hashlib.sha256(encode(value)).hexdigest()


def save(path, value):
    with path.open("xb") as stream:
        stream.write(encode(value))


def load(path):
    raw = path.read_bytes()
    value = json.loads(raw)
    require(raw == encode(value), f"noncanonical or duplicate fields in {path}")
    return value


def cpu_environment(options):
    def read(name):
        return (Path("/sys/devices/system/cpu") / name).read_text().strip()

    ids = [options["control"], *options["cpus"]]
    cores = [(read(f"cpu{i}/topology/physical_package_id"), read(f"cpu{i}/topology/core_id"))
             for i in ids]
    require(len(set(cores)) == len(ids), "control and workers must use distinct physical cores")
    return dict(machine=platform.machine(), kernel=platform.release(), cores=[list(c) for c in cores],
                online=read("online"), smt=read("smt/active"))


def reason(candidate, bits, mode, workload):
    if bits == 64 and candidate in ("dctl", "dcotl"):
        return "WM2 predates 64-bit writer IDs"
    if candidate not in PRIMARY and (workload in EXTENDED or mode == "diagnostic"):
        return "no validated extended or diagnostic dispatch"
    if candidate != "global" and workload in READ_ONLY:
        return "updated publication site unreachable on a read-only request"
    return None


def rows(group):
    # The two attempt limits form one recovery unit. For N=2,3,4 the
    # rotation visits every position 6,4,3 times over the twelve seeds.
    labels = group["labels"]
    offset = (group["seed"] - 1) % len(labels)
    for limit in ([1, 8] if group["seed"] <= 6 else [8, 1]):
        for label in labels[offset:] + labels[:offset]:
            yield label, limit


def schedule(o):
    segment = o["suite"] == "segment"
    full = o["profile"] == "full"
    require(o["profile"] in ("smoke", "full"), "invalid profile")
    require(len(o["cpus"]) == (7 if full else 2), "expected two smoke or seven full worker CPUs")
    require(all(type(v) is int and 0 <= v < 1024 for v in [o["control"], *o["cpus"]]), "CPU ID")
    require(not full or (o["control"] == 0 and o["cpus"] == list(range(2, 16, 2))), "HX90 CPUs")
    for key, allowed in [("ids", PRIMARY if segment else BACKENDS), ("modes", MODES),
                         ("widths", (32, 64))]:
        values = o[key]
        require(values and len(set(values)) == len(values) and set(values) <= set(allowed), key)
    excluded = ["unsynchronized multiworker candidates lack a WM2 real-time argument",
                "2plsf-segmented has no fixed site and is outside the three pool backends"]
    baseline_reason = o.get("baseline_only")
    if baseline_reason is not None:
        require(segment and baseline_reason.strip(), "give the reason for excluding Release")
        excluded.append(f"all Release candidates: {baseline_reason}")
    groups = []
    workloads = ("sum", "replace_pair", "churn", *MANAGEMENT) if segment else STANDARD + EXTENDED
    if o.get("workloads") is not None:
        require(o["workloads"] and set(o["workloads"]) <= set(workloads)
                and len(set(o["workloads"])) == len(o["workloads"]), "workload subset")
        workloads = o["workloads"]
    if o.get("workers") is not None:
        require(full and o["workers"] in (1, 2, 4, 7), "select workers only for a full plan")
    for identity in o["ids"]:
        for bits in o["widths"]:
            if identity == "global" and bits != 32:
                excluded.append("global is width-independent and represented by 32")
                continue
            for mode in o["modes"]:
                for workload in workloads:
                    management = workload in MANAGEMENT
                    if management and mode != "latency":
                        continue
                    why = reason(identity, bits, mode, workload)
                    if why:
                        excluded.append(f"{identity}/{bits}/{mode}/{workload}: {why}")
                    # A/B remain available when there is no applicable Release variant.
                    protocols = []
                    if segment and not management:
                        protocols.append(("parallel", "AB"))
                    if baseline_reason and management:
                        protocols.append(("handoff", "B"))
                    if not why and not baseline_reason:
                        labels = ("BD" if management else "ABCD") if segment else "AC"
                        protocols.append(("handoff", labels))
                    counts = [1, 7] if mode == "diagnostic" else [1, 2, 4, 7]
                    for sync, labels in protocols:
                        for n in ([1] if management else counts if full else [1, 2]):
                            if o.get("workers") not in (None,n):
                                continue
                            for seed in range(1, 13 if full else 3):
                                count = (128 if full else 4) if management else (100000 if full else 20)
                                groups.append(dict(candidate=identity, bits=bits, workload=workload,
                                                   mode=mode, workers=n, seed=seed, sync=sync,
                                                   labels=labels, requests=count))
    require(groups, "no eligible conditions")
    for g in groups:
        g["order"] = [list(row) for row in rows(g)]
    return groups, excluded


def build_key(g, label):
    identity = g["candidate"] if label in "CD" else "baseline"
    return identity + ("/diagnostic" if g["mode"] == "diagnostic" else "/normal")


def evidence(root, groups, full):
    if __package__:
        from . import variants
    else:
        import variants
    keys = {build_key(g, label) for g in groups for label in g["labels"]}
    result = {}
    for key in sorted(keys):
        candidate, profile = key.split("/")
        record = variants.verify(root, candidate, profile == "diagnostic")
        require(record["g05"] == "pass" or (not full and record["g05"] == "smoke"), "G05")
        result[key] = record
    require(len({r["revision"] for r in result.values()}) == 1, "mixed revisions")
    for key in ("profile", "source_sha256", "conditions_sha256", "generator_id"):
        require(len({r[key] for r in result.values()}) == 1, f"mixed {key}")
    require(len({r["build_id"] for r in result.values()}) == len(result), "duplicate variant build")
    return result


def estimate(groups):
    # Each run retains at most this many bytes, plus metadata and summaries.
    # Reserve a second complete copy for recovery. Include filesystem rounding.
    return (16 << 20) + 2 * sum(ceiling(g) + 8192 + 2 * len(g["labels"]) *
                                 (raw_limit(g) + 8192) for g in groups)


def raw_limit(g):
    # Combined JSON inputs, final image and results. Allow bulky diagnostic traces.
    per_request = 512
    if g["workload"] in MANAGEMENT:
        per_request = 2048
    elif g["mode"] == "diagnostic" and g["workload"] in STANDARD + EXTENDED:
        per_request = 1152
    return 262144 + per_request * g["requests"] * g["workers"]


def ceiling(g):
    per_request = 512 if g["workload"] in MANAGEMENT else 24
    return 2 * len(g["labels"]) * (65536 + per_request * g["requests"] * g["workers"])


def manifest(o, builds, env):
    groups, excluded = schedule(o)
    needed = estimate(groups)
    require(needed <= o["storage_bytes"], f"storage limit below {needed} bytes")
    return dict(schema=1, options=o, groups=groups, exclusions=excluded, builds=builds,
                environment=env, thresholds=comparison_stats.THRESHOLDS,
                target_workloads=sorted(comparison_stats.TARGETS), estimated_bytes=needed)


def read_plan(directory, suite):
    m = load(directory / "plan.json")
    require(digest(m) == (directory / "plan.sha256").read_text(), "plan checksum")
    o = m["options"]
    require(o["suite"] == suite, "wrong comparison suite")
    builds = evidence(Path(o["builds"]), schedule(o)[0], o["profile"] == "full")
    require(encode(manifest(o, builds, m["environment"])) == encode(m), "plan or build mismatch")
    return m


def prepare(out, m):
    out.parent.mkdir(parents=True, exist_ok=True)
    require(shutil.disk_usage(out.parent).free >= m["estimated_bytes"], "insufficient space")
    out.mkdir()
    save(out / "plan.json", m)
    (out / "plan.sha256").write_text(digest(m))


def sample_spec(o, g, label, limit):
    spec = dict(backend=BACKENDS[g["candidate"]], bits=g["bits"], workload=g["workload"],
                mode=g["mode"], cpus=o["cpus"][:g["workers"]], attempts=limit,
                requests=g["requests"], seed=g["seed"], sync=g["sync"], control=o["control"])
    if o["suite"] == "segment":
        spec["store"] = "fixed" if label in "AC" else "segmented"
    return spec


def raw_name(index, position):
    return f"raw-{index:06d}-{position}.json.zst"


def probe(m, g, label, limit, raw_path, prior=None, audit=None):
    build = m["builds"][build_key(g, label)]
    spec = sample_spec(m["options"], g, label, limit)
    env = dict(os.environ, STM_COMPARISON_RAW=str(raw_path))
    if audit is not None:
        env.update(LD_PRELOAD=str(audit), I19_WINDOWS="2", COMPARISON_AUDIT="1")
    cmd = [build["binary"], m["options"]["suite"], "replay" if prior else "sample", encode(spec)]
    proc = subprocess.run(cmd, input=encode(prior) if prior else None,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, timeout=600)
    require(not proc.returncode, f"{spec}: probe {proc.returncode}: {proc.stderr[-2000:]!r}")
    if audit is not None:
        require(b"comparison-audit-ok" in proc.stderr, "allocation monitor was not loaded")
    data = json.loads(proc.stdout)
    require(data["build_id"] == build["build_id"], "unexpected executable")
    return dict(label=label, spec=spec, build_id=data["build_id"], data=data)


def measure(m, g, out, index, audit=None):
    return [probe(m, g, label, limit, out / raw_name(index, position), audit=audit)
            for position, (label, limit) in enumerate(rows(g))]


def validate(m, g, records):
    require(len(records) == len(g["labels"]) * 2, "missing or extra row")
    references = {}
    hashes = set()
    for r, (label, limit) in zip(records, rows(g), strict=True):
        spec = sample_spec(m["options"], g, label, limit)
        require(r["label"] == label and r["spec"] == spec and
                r["build_id"] == m["builds"][build_key(g, label)]["build_id"], "wrong side or run")
        d = r["data"]
        require(d["build_id"] == r["build_id"], "actual build ID mismatch")
        compression = d["archive"]["compression"]
        require(0 < compression["bytes"] <= raw_limit(g) and
                0 < compression["compressed_bytes"] <= raw_limit(g) + 4096, "raw archive size")
        total = spec["requests"] * g["workers"]
        require(d["requests"] == total and type(d["successes"]) is int
                and 0 <= d["successes"] <= total and type(d["elapsed_ns"]) is int
                and d["elapsed_ns"] > 0, "invalid counts or time")
        terms = d["terminals"]
        valid = {"success", "retry_limit"}
        if g["workload"] in ("ring", "churn"):
            valid.add("would_block")
        if g["workload"] == "cancel":
            valid.add("cancelled")
        require(all(type(n) is int and n >= 0 and (k in valid or n == 0) for k, n in terms.items())
                and sum(terms.values()) == total
                and terms.get("success", 0) + terms.get("cancelled", 0) == d["successes"],
                "invalid terminal counts")
        require(len(d["latency_ns"]) == (d["successes"] if g["mode"] == "latency" else 0)
                and all(type(x) is int and x >= 0 for x in d["latency_ns"]), "invalid latency")
        require(len(d["input_hash"]) == 64, "invalid input hash")
        hashes.add(d["input_hash"])
        e = d["extra"]
        identity = [e["programs"], e["layout"]]
        require(e["backend"] == spec["backend"] and e["bits"] == spec["bits"], "measured configuration")
        if "store" in spec:
            suffix = "-64" if g["bits"] == 64 else ""
            if g["mode"] == "diagnostic" and g["candidate"] != "global":
                suffix += "-diagnostic"
            require(e["cpus"] == spec["cpus"] and e["backend_id"] == spec["backend"] + suffix,
                    "segment backend or placement")
            require(e["attempts"] >= total and 0 <= e["conflicts"] <= e["attempts"],
                    "segment attempt counts")
            if g["workload"] not in MANAGEMENT:
                require(e["attempts"] == total + e["conflicts"] - terms.get("retry_limit", 0)
                        and e["attempts"] <= limit * total and len(e["diagnostics"]) == g["workers"],
                        "invalid attempt counts")
        else:
            require(e["backend"] == spec["backend"] and e["bits"] == g["bits"] and
                    e["writer_id_bits"] == (32 if g["candidate"] in ("dctl","dcotl") else None),
                    "wrong backend or width")
            require([w["cpu"] for w in e["workers"]] == spec["cpus"], "wrong CPU")
        if g["workload"] in MANAGEMENT:
            stages = e["stages_ns"]
            grow = g["workload"] == "grow"
            active = {"initial", "reserve", "prepare", "whole"}
            active.update({"publish", "resubmit", "pop", "trim"} if grow else {"cancel"})
            if grow and g["candidate"] != "global":
                active.add("reclaim")
            require(e["attempts"] == total * (4 if grow else 3) and not e["conflicts"]
                    and e["resubmission_limit"] == 1 and stages["whole"] == d["latency_ns"]
                    and sum(stages["whole"]) == d["elapsed_ns"]
                    and active == {k for k, v in stages.items() if v}
                    and all(len(stages[k]) == total for k in active)
                    and all(type(t) is int and t >= 0 for values in stages.values() for t in values),
                    "invalid growth stages")
        key = spec.get("store")
        require(references.setdefault(key, identity) == identity, "layout or program mismatch")
    require(len(hashes) == 1, "input mismatch")


def filename(index):
    return f"group-{index:06d}.json"


def packet(plan_hash, index, records):
    return {"rows": records, "sha256": digest([plan_hash, index, records])}


def read_group(path, m, plan_hash, index):
    g = m["groups"][index]
    require(path.is_file() and path.stat().st_size <= ceiling(g), "missing or oversized group")
    value = load(path)
    require(isinstance(value, dict), "invalid group object")
    require("interrupted" not in value, f"interrupted: {value.get('interrupted')}")
    records = value["rows"]
    require(value == packet(plan_hash, index, records), "group checksum")
    validate(m, g, records)
    for pos, (record, (label, limit)) in enumerate(zip(records, rows(g), strict=True)):
        raw = path.parent / raw_name(index, pos)
        archive = record["data"]["archive"]
        require(raw.is_file() and raw.stat().st_size == archive["compression"]["compressed_bytes"],
                "missing raw archive or wrong size")
        replayed = probe(m, g, label, limit, raw, archive)
        require(encode(replayed) == encode(record), "saved row differs from replay")
    return records


def inspect(directory, m, parallel=False):
    names = {"plan.json", "plan.sha256"}
    for i, g in enumerate(m["groups"]):
        names.add(filename(i))
        names.update(raw_name(i, j) for j, _ in enumerate(rows(g)))
    require(all(p.name in names for p in directory.iterdir()), "unexpected output or duplicate group")
    key = digest(m)

    def check(item):
        i, g = item
        try:
            records = read_group(directory / filename(i), m, key, i)
        except (OSError, TypeError, ValueError, KeyError, AttributeError, IndexError, OverflowError, RecursionError,
                subprocess.SubprocessError) as exc:
            return i, g, None, str(exc)[:300] or type(exc).__name__
        return i, g, records, None

    tasks = enumerate(m["groups"])
    if parallel and m["options"]["profile"] == "smoke":
        with ThreadPoolExecutor(max_workers=6) as pool:
            yield from pool.map(check, tasks)
    else:
        yield from map(check, tasks)


def run(m, out, previous=None):
    o = m["options"]
    require(cpu_environment(o) == m["environment"], "environment changed")
    if o["profile"] == "full":
        subprocess.run(["python3", "-B", HERE.parent / "hx90.py", "check"], check=True)
    prepare(out, m)
    key = digest(m)
    count = 0
    source = inspect(previous, m) if previous else (
        (i, g, None, None) for i, g in enumerate(m["groups"]))
    for i, g, records, _ in source:
        try:
            if records is None:
                records = measure(m, g, out, i)
                validate(m, g, records)
                count += 1
            else:
                for pos, _ in enumerate(records):
                    name = raw_name(i, pos)
                    shutil.copyfile(previous / name, out / name)
            payload = encode(packet(key, i, records))
            require(len(payload) <= ceiling(g), "group exceeds storage estimate")
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, KeyboardInterrupt) as exc:
            save(out / filename(i), {"interrupted": repr(exc)[:3000]})
            raise
        with (out / filename(i)).open("xb") as stream:
            stream.write(payload)
            stream.flush()
            os.fsync(stream.fileno())
    print(f"{count} groups measured, {len(m['groups']) - count} reused")


def audit(m):
    require(m["options"]["suite"] == "segment" and m["options"]["profile"] == "smoke",
            "audit requires a segment smoke plan")
    with tempfile.TemporaryDirectory() as tmp:
        lib = Path(tmp) / "recording.so"
        subprocess.run(["cc", "-std=gnu11", "-shared", "-fPIC", "-O2", HERE / "recording.c",
                        "-o", lib], check=True)
        checked = 0
        for index, g in enumerate(m["groups"]):
            if g["workload"] not in MANAGEMENT and g["seed"] == 1:
                result = measure(m, g, Path(tmp), index, lib)
                validate(m, g, result)
                checked += len(result)
        require(checked, "empty audit")
        print(f"{checked} normal probes, two allocation-free windows per probe")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=["segment", "ordering"])
    actions = parser.add_subparsers(required=True, dest="action")
    plan = actions.add_parser("plan")
    plan.add_argument("--profile", choices=["smoke", "full"], default="smoke")
    plan.add_argument("--control-cpu", type=int, default=0)
    plan.add_argument("--worker-cpus", default="2,4")
    plan.add_argument("--baseline-only", metavar="REASON", help="exclude Release from D5")
    plan.add_argument("--ids", help="comma-separated candidate IDs")
    plan.add_argument("--widths", default="32,64")
    plan.add_argument("--workloads", help="comma-separated workload subset")
    plan.add_argument("--workers", type=int, help="partition a full plan by worker count")
    plan.add_argument("--modes", default=",".join(MODES))
    plan.add_argument("--storage-bytes", type=int, required=True)
    plan.add_argument("--builds", type=Path, required=True)
    plan.add_argument("--out", type=Path, required=True)
    for name in ("verify-plan", "run", "resume", "verify", "summarize", "audit"):
        action = actions.add_parser(name)
        if name == "run":
            action.add_argument("--plan", type=Path, required=True, dest="directory")
        else:
            action.add_argument("directory", type=Path)
        if name in ("run", "resume", "summarize"):
            action.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.action == "plan":
        default = PRIMARY if args.suite == "segment" else BACKENDS
        o = dict(suite=args.suite, profile=args.profile, control=args.control_cpu,
                 cpus=list(map(int, args.worker_cpus.split(","))),
                 ids=args.ids.split(",") if args.ids else list(default),
                 widths=list(map(int, args.widths.split(","))), modes=args.modes.split(","),
                 builds=str(args.builds.resolve()), storage_bytes=args.storage_bytes,
                 baseline_only=args.baseline_only, workers=args.workers,
                 workloads=args.workloads.split(",") if args.workloads else None)
        builds = evidence(args.builds, schedule(o)[0], o["profile"] == "full")
        m = manifest(o, builds, cpu_environment(o))
        prepare(args.out, m)
    else:
        if hasattr(args, "out"):
            require(not args.out.resolve().is_relative_to(args.directory.resolve()),
                    "output must be outside the source directory")
        m = read_plan(args.directory, args.suite)
    if args.action in ("verify-plan", "plan"):
        print(f"{len(m['groups'])} groups, {m['estimated_bytes']} estimated bytes")
    elif args.action == "audit":
        audit(m)
    elif args.action in ("run", "resume"):
        run(m, args.out, args.directory if args.action == "resume" else None)
    else:
        source = inspect(args.directory, m, parallel=True)
        if args.action == "verify":
            errors = [(i, message) for i, _, records, message in source if records is None]
            require(not errors, f"{len(errors)} invalid groups: {errors[:5]}")
            print(f"{len(m['groups'])} verified groups")
        else:
            comparison_stats.summarize(m, source, args.out)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
