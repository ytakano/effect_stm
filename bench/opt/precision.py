"""OPT6–10 normal-boot paired comparisons. Run as python3 -B -m bench.opt.precision."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from itertools import product
import json
from pathlib import Path
import shutil
import subprocess
import time

from bench import hx90_snapshot
from . import run as fixed
from .segmented import run as seg
from .segmented.run import require, sha256

CPUS = [4, 0, 2]
REQUESTS = {"throughput": 10_000, "latency": 2_000}
SEGMENT = dict(requests=16384, control_cpu=4, cpus=[0, 2], samples=512)
SIDES = fixed.SIDES
COMPARISONS = ("aa", "pins", "dsl", "generator", "mask", "combined")


def schedule(second):
    for seed in range(13):
        first = (seed % 2 == 1) != second
        yield seed, SIDES if first else SIDES[::-1]


def settings(name, kind, second):
    return dict(comparison=name, kind=kind, second=second, cpus=CPUS, fixed=REQUESTS,
                segment=SEGMENT, schedule=[[i, list(order)] for i, order in schedule(second)],
                limits=fixed.LIMITS, confidence="median sign interval >= 95%")


def configuration(suite, width, mode, seed):
    source = fixed.configuration(suite, width, "throughput")
    return (source.replace('"throughput"', f'"{mode}"')
            .replace("seeds = [11, 29]", f"seeds = [{seed}]")
            .replace("requests_per_worker = 1000", f"requests_per_worker = {REQUESTS[mode]}"))


def environment():
    # Preserve the dedicated-boot checker and its mismatches for comparison.
    data = hx90_snapshot.snapshot()
    data["scaling_cur_khz"] = {
        cpu: hx90_snapshot.optional(Path(f"/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_cur_freq"))
        for cpu in CPUS}
    data["effective_frequency_khz"] = None
    data["frequency_access"] = {
        "perf_event_paranoid": hx90_snapshot.optional(Path("/proc/sys/kernel/perf_event_paranoid")),
        "msr_available": all(Path(f"/dev/cpu/{cpu}/msr").exists() for cpu in CPUS),
    }
    data["resolution_ns"] = time.get_clock_info("monotonic").resolution * 1e9
    clocks = [time.monotonic_ns() for _ in range(10001)]
    data["clock_pair_median_ns"] = sorted(b - a for a, b in zip(clocks, clocks[1:]))[5000]
    return data


def check_environment(before, after):
    policies = before["policies"]
    require(before["product"] == "HX90" and before["smt_active"] == "1"
            and not before["isolated"]
            and all(policies[str(i)]["scaling_governor"] == "powersave" for i in CPUS),
            "normal boot")
    for k in ("product", "model", "bios", "microcode", "online", "topology", "policies",
              "smt_active", "clocksource", "kernel", "isolated", "affinity", "cgroup_limits"):
        require(before[k] == after[k], f"environment changed: {k}")
    topology = before["topology"]
    require(len({topology[str(i)]["core_id"] for i in CPUS}) == 3, "physical cores")


def batches(kind):
    if kind == "segmented":
        yield "segmented", None
    else:
        for axes in product(*fixed.AXES.values()):
            yield "-".join(map(str, axes)), axes


def jobs(meta):
    for prefix, axes in batches(meta["kind"]):
        for seed, order in schedule(meta["second"]):
            for side in order:
                yield f"{prefix}/{seed:02}/{side}", axes, seed, side


def driver_conditions(source):
    # Use the actual release build's Cargo fingerprint, including effective flags.
    path, = (source / "target/release/.fingerprint").glob("*/bin-segmented-comparison.json")
    info = json.loads(path.read_text())
    require(sha256(source / "driver") == sha256(source / "target/release/segmented-comparison"),
            "driver does not match build")
    return dict(driver=sha256(source / "src/main.rs"), **{
        k: info[k] for k in ("rustc", "profile", "rustflags", "config", "compile_kind")})


def identify(root, meta):
    kind = meta["kind"]
    hashes = []
    for side in SIDES:
        binary = root / side / ("driver" if kind == "segmented" else "stm-bench")
        digest = sha256(binary)
        hashes.append(digest)
        if kind == "fixed":
            require(meta["builds"][side]["sha256"] == digest, "fixed binary")
            receipt = binary.with_name(f"stm-bench.{digest}.g05.json")
            require(fixed.reviewed({"g05": json.loads(receipt.read_text())}, digest), "G05")
        else:
            require(meta["builds"][side]["binary_sha256"] == digest, "driver")
    aa = meta["comparison"] == "aa"
    require((hashes[0] == hashes[1]) == aa, "binary identity")
    if kind == "segmented":
        a, b = (meta["builds"][s] for s in SIDES)
        require((a["sources_sha256"] == b["sources_sha256"]) == aa, "source identity")
        require(a["lock_sha256"] == b["lock_sha256"], "driver lock")
        if not aa:
            require(a["conditions"] == b["conditions"], "driver build settings")
    return hashes


def measure(args):
    root = args.out
    root.mkdir(parents=True)
    meta = settings(args.name, args.kind, args.second)
    meta["builds"] = {}
    for side, source in zip(SIDES, (args.base, args.candidate)):
        dest = root / side
        if args.kind == "fixed":
            meta["builds"][side] = fixed.snapshot(source, dest)
        else:
            dest.mkdir()
            shutil.copy2(source / "driver", dest)
            build = json.loads((source / "build.json").read_text())
            require(build["lock_sha256"] == sha256(source / "Cargo.lock"), "driver lock")
            build["conditions"] = driver_conditions(source)
            require(build["conditions"]["driver"] == sha256(seg.HERE / "main.rs"), "driver source")
            meta["builds"][side] = build
    meta["hashes"] = identify(root, meta)
    (root / "metadata.json").write_text(json.dumps(meta, indent=2))
    before = environment()
    (root / "before.json").write_text(json.dumps(before))
    check_environment(before, before)
    records = {}
    try:
        with (root / "commands.log").open("x") as log:
            for name, axes, seed, side in jobs(meta):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                if axes:
                    cfg = path.with_suffix(".toml")
                    cfg.write_text(configuration(*axes, seed))
                    cmd = [root / side / "stm-bench", "run", "--config", cfg, "--out", path,
                           "--control-cpu", "4", "--worker-cpus", "0,2"]
                    subprocess.run(cmd, stdout=log, stderr=subprocess.STDOUT, check=True)
                    records[name] = [sha256(path / f) for f in ("manifest.json", "runs.jsonl")]
                else:
                    with path.open("xb") as f:
                        subprocess.run([root / side / "driver", str(seed), str(SEGMENT["requests"]),
                                        *map(str, CPUS), str(SEGMENT["samples"])], stdout=f, check=True)
                    records[name] = sha256(path)
    finally:
        after = environment()
        (root / "after.json").write_text(json.dumps(after))
    check_environment(before, after)
    (root / "records.json").write_text(json.dumps(records, indent=2))


def load(root):
    meta = json.loads((root / "metadata.json").read_text())
    require(meta["comparison"] in COMPARISONS and meta["kind"] in ("fixed", "segmented")
            and type(meta["second"]) is bool, "comparison")
    expected = settings(meta["comparison"], meta["kind"], meta["second"])
    require(all(meta[k] == v for k, v in expected.items()), "settings")
    require(identify(root, meta) == meta["hashes"], "binaries")
    before = json.loads((root / "before.json").read_text())
    check_environment(before, json.loads((root / "after.json").read_text()))
    meta["environment"] = before
    records = json.loads((root / "records.json").read_text())
    require(list(records) == [job[0] for job in jobs(meta)], "incomplete schedule")
    for name, axes, seed, side in jobs(meta):
        path = root / name
        if axes:
            require(records[name] == [sha256(path / f) for f in ("manifest.json", "runs.jsonl")],
                    f"journal {name}")
            require(path.with_suffix(".toml").read_text() == configuration(*axes, seed), "config")
        else:
            require(records[name] == sha256(path), f"segment {name}")
    return meta


def verify(root, out):
    meta = load(root)
    out.mkdir(parents=True)

    def check(job):
        name, axes, seed, side = job
        path = root / name
        tables = out / name
        tables.parent.mkdir(parents=True, exist_ok=True)
        with tables.with_suffix(".log").open("x") as log:
            fixed.process(root / side / "stm-bench", path, path.with_suffix(".toml"), CPUS, log, tables)

    if meta["kind"] == "fixed":
        with ThreadPoolExecutor(max_workers=6) as pool:
            list(pool.map(check, jobs(meta)))
    from .intervals import extract
    extract(root, out, meta)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(required=True, dest="action")
    build = actions.add_parser("build")
    build.add_argument("source", type=Path)
    run = actions.add_parser("run")
    run.add_argument("kind", choices=["fixed", "segmented"])
    run.add_argument("name", choices=COMPARISONS)
    run.add_argument("base", type=Path)
    run.add_argument("candidate", type=Path)
    run.add_argument("--second", action="store_true")
    check = actions.add_parser("verify")
    check.add_argument("root", type=Path)
    for p in (build, run, check):
        p.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.action == "build":
        info = seg.build(args.source.resolve(), args.out.resolve())
        (args.out / "build.json").write_text(json.dumps(info, indent=2))
    elif args.action == "run":
        measure(args)
    else:
        verify(args.root, args.out)


if __name__ == "__main__":
    main()
