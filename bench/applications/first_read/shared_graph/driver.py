"""Build, collect and independently recheck paired parallel graph replays."""
import argparse
from array import array
from collections import Counter
import gzip
from itertools import combinations, product
import os
from pathlib import Path
import re
from statistics import median
import struct
import subprocess
import tempfile
import time

from bench import hx90
from bench.stamp import runner
from ...records import decode, digest, encode, file_hash, fixed, integer, require, seal, unseal
from ...optimization.environment import check_probes
from ...runner import environment, source
from .. import calls, tables
from ..design import LAYOUTS
from ..graph_mutex import ARMS, BLOCKS, BUILD, ORDERS
from ..series import sha256
from . import capture


HERE = Path(__file__).resolve().parent
SOURCE = HERE / "replay.rs"
EXTERNS = ("stm_spi", "stm_backends", "sha2", "rustix", "serde_json", "stm_bench_clock")
MODES = ("none", "all")
COUNTS = {"requested", "successful", "calls", "attempts", "conflicts", "limits", "checksum"}
MASK = (1 << 64) - 1
SLOTS = 1 << 19
RESUBMITS = 16_384
CLOCK = dict(interval_ms=100, tolerance_ppm=100, max_width_ns=10_000, fixed_error_ns=500)


def build_inputs(root):
    deps = root/"build/release/deps"
    for layout in LAYOUTS:
        calls.verified(root/layout, "isolated")
    return dict(source=file_hash(SOURCE), stamp=file_hash(root/"stm-bench.json"),
                rustc=(root/"rustc.txt").read_text(), linker=file_hash(root/"cc"),
                dependencies={p.name: file_hash(p) for p in deps.iterdir() if p.suffix in (".rlib", ".so")})


def check_build(build):
    require(set(build) == {"source", "stamp", "rustc", "linker", "dependencies", "link"}
            and build["source"] == file_hash(SOURCE) and sha256(build["stamp"])
            and build["rustc"].startswith("rustc ") and build["linker"] == file_hash(HERE.parent/"link.py"),
            "wrong replay source or build")
    deps, link = build["dependencies"], build["link"]
    require(all(re.fullmatch(r"lib\w+-[a-f0-9]+\.(rlib|so)", k) and sha256(v)
                for k, v in deps.items()), "invalid dependencies")
    require(set(link) == {"inputs", "outputs"} and isinstance(link["inputs"], list)
            and all(map(sha256, link["inputs"])) and set(link["outputs"]) == set(LAYOUTS)
            and all(map(sha256, link["outputs"].values()))
            and len(set(link["outputs"].values())) == len(LAYOUTS), "invalid replay link")
    for name in EXTERNS:
        require(sum(k.startswith(f"lib{name}-") and k.endswith(".rlib") and v in link["inputs"]
                    for k, v in deps.items()) == 1, f"missing or ambiguous linked {name}")


def linked(root):
    build = dict(build_inputs(root), link=decode((root/"read_graph.json").read_bytes()))
    check_build(build)
    for layout, expected in build["link"]["outputs"].items():
        require(file_hash(root/layout/"bin/ordered/read_graph") == expected, "wrong replay binary")
    return build


def compile_graph(root):
    test, binary = root/"build/test_graph", root/"build/read_graph"
    paths = [root/BUILD, root/"read_graph.json", test, binary,
             *(root/layout/"bin/ordered/read_graph" for layout in LAYOUTS)]
    require(not any(os.path.lexists(path) for path in paths), "graph build already exists")
    before = build_inputs(root)
    code = SOURCE.read_bytes()
    require(before["source"] == runner.sha(code) and before["linker"] == file_hash(HERE.parent/"link.py")
            and before["rustc"] == subprocess.check_output(["rustc", "+stable", "-Vv"], text=True),
            "source, compiler or linker changed")
    deps = root/"build/release/deps"
    stamp = decode((root/"stm-bench.json").read_bytes())
    cmd = ["rustc", "+stable", "--edition=2024", "-O", "-D", "warnings",
           "--crate-name", "read_graph", "-L", f"dependency={deps}"]
    for name in EXTERNS:
        lib, = [p for p in deps.glob(f"lib{name}-*.rlib") if before["dependencies"][p.name] in stamp["inputs"]]
        cmd += ["--extern", f"{name}={lib}"]
    subprocess.run([*cmd, "--test", "-", "-o", test], input=code, check=True)
    subprocess.run([test], check=True)
    require(before == build_inputs(root), "replay inputs changed during tests")
    subprocess.run([*cmd, "-C", f"linker={root/'cc'}", "-", "-o", binary], input=code, check=True)
    build = linked(root)
    require(build == dict(before, link=build["link"]) and file_hash(binary) == build["link"]["outputs"]["normal"],
            "replay inputs changed during compilation")
    with (root/BUILD).open("x") as stream:
        stream.write(encode(seal(build))+"\n")


def identity(root):
    record = decode((root/BUILD).read_bytes())
    require(unseal(record) == linked(root), "replay release changed")
    return record


def checksums(path, spec):
    """Count repeated reads independently, including reads preceding the first write."""
    require(20 <= path.stat().st_size <= 256 << 20, "invalid trace size")
    data = memoryview(path.read_bytes())
    header = (b"SGR1", *(spec[k] for k in ("workers", "phases", "slots", "transactions")))
    require(struct.unpack_from("<4s4I", data) == header and runner.sha(data) == spec["sha256"],
            "wrong trace identity")
    _, workers, phases, slots, transactions = header
    require(1 <= workers <= 7 and 1 <= phases <= 2 and 1 <= slots <= SLOTS
            and 1 <= transactions <= 2_000_000, "invalid replay dimensions")
    counts = [[0] * workers for _ in range(phases)]
    reads = [array("I", [0]) * slots for _ in range(workers)]
    written = bytearray(slots)
    offset = 20
    for _ in range(transactions):
        require(offset + 16 <= len(data), "truncated transaction")
        phase, worker, site, length = struct.unpack_from("<4I", data, offset)
        offset += 16
        end = offset + 4 * length
        require(phase < phases and worker < workers and site and length <= 65536 and end <= len(data),
                "invalid transaction")
        counts[phase][worker] += 1
        local = reads[worker]
        for op, in struct.iter_unpack("<I", data[offset:end]):
            slot = op & 0x7fffffff
            require(slot < slots, "invalid slot")
            if op != slot:
                written[slot] = 1
            else:
                local[slot] += 1
        offset = end
    require(offset == len(data) and counts == spec["by_phase"], "wrong end or worker assignment")
    return [sum((i + 1) * n for i, n in enumerate(local) if written[i]) & MASK for local in reads]


def read_inputs(inputs):
    manifest = decode((inputs/"manifest.json").read_bytes())
    capture.check_manifest(manifest)
    values = {}
    for name, spec in manifest["cases"].items():
        path = inputs/f"{name}.bin"
        values[name] = checksums(path, spec)
        stats = capture.inspect(path, name.rsplit("-w", 1)[0], spec["workers"])
        require(encode(stats) == encode({k: spec[k] for k in stats}), "wrong capture statistics")
    return dict(manifest=manifest, checksums=values)


def plan(inputs, blocks, layouts, overrides):
    rounds = dict.fromkeys(inputs["manifest"]["cases"], 1)
    seen = set()
    for item in overrides:
        name, value = item.split("=")
        require(name in rounds and name not in seen, f"unknown or duplicate input {name}")
        rounds[name] = int(value)
        seen.add(name)
    return dict(inputs=inputs, blocks=blocks, layouts=list(layouts), rounds=rounds)


def jobs(config):
    require(set(config) == {"inputs", "blocks", "layouts", "rounds"}, "invalid plan")
    inputs, blocks, layouts, rounds = (config[k] for k in ("inputs", "blocks", "layouts", "rounds"))
    capture.check_manifest(inputs["manifest"])
    cases = inputs["manifest"]["cases"]
    require(integer(blocks) and blocks in (1, 2, BLOCKS) and layouts
            and layouts == [layout for layout in LAYOUTS if layout in layouts]
            and set(inputs) == {"manifest", "checksums"} and cases
            and cases.keys() == inputs["checksums"].keys() == rounds.keys(), "invalid schedule")
    names = sorted(cases)
    for name, spec in cases.items():
        values = inputs["checksums"][name]
        require(1 <= spec["slots"] <= SLOTS and 1 <= spec["transactions"] <= 2_000_000
                and 1 <= spec["max_ops"] <= 65536 and 1 <= spec["max_reads"] <= 1024
                and 1 <= spec["max_writes"] <= 256
                and len(values) == spec["workers"] and all(integer(x) and x <= MASK for x in values)
                and integer(rounds[name]) and 1 <= rounds[name] <= 1_000_000
                and rounds[name]*spec["transactions"] <= 25_000_000, "invalid checksum or rounds")
        require(all(map(sum, zip(*spec["by_phase"], strict=True)))
                and (spec["workers"] == 1 or spec["shared_written_slots"] > 0), "idle or private workload")
    for b, j, k, m in product(range(blocks), range(len(names)), range(len(layouts)), range(2)):
        i, position = (j + b) % len(names), (k + b) % len(layouts)
        name = names[i]
        for arm in ORDERS[(b + 2*i + position + m) % len(ORDERS)]:
            yield dict(case=name, block=b+1, layout=layouts[position], mode=MODES[m], arm=arm, rounds=rounds[name])


def check_calibration(cal):
    require(isinstance(cal, list) and len(cal) == 7, "missing clock calibration")
    for cpu, item in zip(hx90.CPUS[1:], cal, strict=True):
        require(set(item) == {"cpu", "hz", "config", "bursts", "capabilities", "rounding", "slopes_hz"}
                and integer(item["cpu"]) and item["cpu"] == cpu and encode(item["config"]) == encode(CLOCK)
                and item["rounding"] == "NearestTiesUp" and len(item["bursts"]) == 5
                and all(len(burst) == 3 for burst in item["bursts"]) and len(item["slopes_hz"]) == 4
                and all(map(integer, item["slopes_hz"])) and integer(item["capabilities"]["aux"])
                and integer(item["hz"]) and 1_000_000 <= item["hz"] <= 100_000_000_000
                and item["hz"] == median(item["slopes_hz"][:3]), "invalid clock calibration")


def check_trace(trace, worker, cal, start, end):
    # Rust checks frequency drift and cross-core offsets before emitting the row.
    # Bind each saved inspection to its CPU, calibration, process and call count.
    points, accepted = trace["inspections"], trace["accepted"]
    anchor = min(cal["bursts"][-1], key=lambda s: s["after"]["ticks"] - s["before"]["ticks"])
    require(set(trace) == {"cpu", "hz", "config", "anchor", "accepted", "inspections", "batch", "fault"}
            and trace["fault"] is None and trace["cpu"] == worker["cpu"] == cal["cpu"]
            and trace["hz"] == cal["hz"] and trace["config"] == cal["config"] and trace["anchor"] == anchor
            and integer(accepted) and 2 <= accepted <= 256 and accepted <= len(points) <= 3*accepted,
            "wrong clock trace")
    begin, finish = trace["batch"]
    require(integer(begin) and integer(finish) and start <= begin < finish <= end, "invalid clock batch")
    prior, request, count, retries = anchor, 0, 0, 0
    for point in points:
        sample = point["sample"]
        left, right = sample["before"], sample["after"]
        require(count < accepted and integer(point["request"]) and request <= point["request"] <= worker["calls"]
                and (not retries or point["request"] == request)
                and integer(sample["raw"]) and integer(left["ticks"]) and integer(right["ticks"])
                and left["aux"] == right["aux"] == cal["capabilities"]["aux"]
                and prior["after"]["ticks"] <= left["ticks"] <= right["ticks"]
                and start <= sample["raw"] <= end and prior["raw"] < sample["raw"], "invalid clock inspection")
        phase = "Start" if not count else "Finish" if count == accepted-1 else "Periodic"
        request, prior = point["request"], sample
        require(point["phase"] == phase and (
            (phase == "Start" and request == 0 and sample["raw"] <= begin)
            or (phase == "Finish" and request == worker["calls"] and sample["raw"] >= finish)
            or (phase == "Periodic" and begin <= sample["raw"] <= finish)), "wrong inspection phase or count")
        if (right["ticks"] - left["ticks"]) * 10**9 <= cal["hz"] * CLOCK["max_width_ns"]:
            count += 1
            retries = 0
        else:
            retries += 1
            require(retries <= 2, "excessive clock retries")
    require(count == accepted, "missing clock inspection")


def check(job, row, inputs, start, end, cal):
    name, arm, rounds = job["case"], job["arm"], job["rounds"]
    spec = inputs["manifest"]["cases"][name]
    n = spec["workers"]
    meta = dict(engine=arm, mode=job["mode"], rounds=rounds, input_sha256=spec["sha256"],
                workers=n, phases=spec["phases"], slots=spec["slots"])
    require(set(row) == meta.keys() | COUNTS | {"elapsed_ns", "p99_ns", "per_worker", "traces"}
            and encode(meta) == encode({k: row[k] for k in meta}), f"wrong replay metadata {job}")
    elapsed, p99, workers = row["elapsed_ns"], row["p99_ns"], row["per_worker"]
    require(integer(elapsed) and 0 < elapsed <= end-start and isinstance(workers, list) and len(workers) == n,
            "wrong elapsed time or worker count")
    require((integer(p99) and 0 < p99 <= elapsed) if job["mode"] == "all" else p99 is None, "wrong p99")
    traces = row["traces"]
    require(isinstance(traces, list) and len(traces) == (n if p99 is not None else 0), "wrong trace count")
    for i, worker in enumerate(workers):
        requested = rounds * sum(phase[i] for phase in spec["by_phase"])
        checksum = rounds * inputs["checksums"][name][i] & MASK
        require(set(worker) == COUNTS | {"worker", "cpu", "start_ns", "end_ns"}
                and all(map(integer, worker.values())) and worker["worker"] == i and worker["cpu"] == 2*(i+1)
                and worker["requested"] == worker["successful"] == requested and worker["checksum"] == checksum
                and worker["start_ns"] < worker["end_ns"] <= elapsed, f"wrong worker {i} result in {job}")
        calls_n, attempts, conflicts, limits = (worker[k] for k in ("calls", "attempts", "conflicts", "limits"))
        require(calls_n == requested + limits and limits <= RESUBMITS * requested
                and (p99 is None or calls_n <= 2 * requested + RESUBMITS), "invalid call count")
        if traces:
            require(traces[i]["batch"][0] == traces[0]["batch"][0], "different RAW batch starts")
            check_trace(traces[i], worker, cal[i], start, end)
        if arm == "mutex":
            require(attempts == conflicts == limits == 0, "mutex reported STM attempts")
        else:
            require(attempts == requested + conflicts and 8 * limits <= conflicts and attempts <= 8 * calls_n
                    and (n != 1 or not conflicts), "invalid attempt count")
    starts, ends = (list(w[key] for w in workers) for key in ("start_ns", "end_ns"))
    require(min(starts) == 0 and max(ends) == elapsed and max(starts) < min(ends), "invalid worker overlap")
    for k in COUNTS:
        total = sum(w[k] for w in workers)
        require(integer(row[k]) and row[k] == (total & MASK if k == "checksum" else total), f"wrong total {k}")
    if p99 is not None:
        # At least floor(calls/100) + 1 calls took p99 or longer.
        spans = [end-start for start, end in zip(starts, ends, strict=True)]
        require(p99 <= max(spans) and (row["calls"]//100 + 1)*p99 <= sum(spans), "impossible p99")
    return (min(ends) - max(starts)) / elapsed


def report(config, samples, cal):
    check_calibration(cal)
    data, previous = {}, 0
    for job, sample in zip(jobs(config), samples, strict=True):
        require(set(sample) == {"job", "row", "start", "end", "sources"}
                and encode(sample["job"]) == encode(job), "out-of-order replay")
        require(sample["sources"] == ["hpet", "hpet"], "wrong clocksource")
        start, end, row = sample["start"], sample["end"], sample["row"]
        require(integer(start) and integer(end) and previous <= start < end <= MASK, "overlapping processes")
        previous = end
        overlap = check(job, row, config["inputs"], start, end, cal)
        key = job["layout"], job["case"], job["arm"], job["mode"]
        data.setdefault(key, []).append(dict(
            rate=row["successful"] * 1e9 / row["elapsed_ns"], p99_ns=row["p99_ns"],
            elapsed_ns=row["elapsed_ns"], overlap=overlap, calls=row["calls"], limits=row["limits"],
            conflicts=row["conflicts"], attempts=row["attempts"],
            conflicts_per_attempt=row["conflicts"]/row["attempts"] if row["attempts"] else None,
            attempts_per_success=row["attempts"]/row["successful"] if row["attempts"] else None,
            limits_per_call=row["limits"]/row["calls"] if row["attempts"] else None))
    medians, comparisons = [], []
    for layout, name in product(config["layouts"], sorted(config["rounds"])):
        spec = config["inputs"]["manifest"]["cases"][name]
        rounds = config["rounds"][name]
        base = dict(layout=layout, case=name, workers=spec["workers"], rounds=rounds,
                    successful=spec["transactions"]*rounds, n=config["blocks"])
        absolute = {}
        for arm, mode in product(ARMS, MODES):
            group = data[layout, name, arm, mode]
            values = {k: median(r[k] for r in group) if v is not None else None for k, v in group[0].items()}
            absolute[arm, mode] = values
            medians.append(dict(base, arm=arm, mode=mode, **values, overlap_min=min(r["overlap"] for r in group)))
        for left, right in combinations(ARMS, 2):
            row = dict(base, left=left, right=right)
            # Equal successful counts cancel exactly in each paired throughput ratio.
            for key, mode, column in (("speed", "none", "elapsed_ns"), ("p99", "all", "p99_ns")):
                order = (right, left) if key == "speed" else (left, right)
                a, b = (data[layout, name, arm, mode] for arm in order)
                ratios = [y[column]/x[column] for x, y in zip(a, b, strict=True)]
                tables._estimate(row, key, ratios)
                row[key+"_wins"] = sum(v > 1 if key == "speed" else v < 1 for v in ratios)
            for side, arm in (("left", left), ("right", right)):
                for key in ("rate", "p99_ns", "conflicts_per_attempt", "limits_per_call", "attempts_per_success"):
                    row[side+"_"+key] = absolute[arm, "all" if key == "p99_ns" else "none"][key]
            comparisons.append(row)
    return {"medians.csv": tables.csv_bytes(medians), "comparisons.csv": tables.csv_bytes(comparisons)}


def preflight(root, before):
    probes = runner.invoke("preflight", binary=root/"normal/bin/ordered/stm-bench")
    check_probes(probes, fixed(before))
    cal = probes["session"]["cal"]
    check_calibration(cal)
    return cal


def check_machine(summary):
    kernel = summary["kernel"]
    require(isinstance(kernel, str) and kernel and "/" not in kernel and sha256(summary["boot_sha256"])
            and sha256(summary["fixed_sha256"]), "invalid environment identity")
    expected = dict(product="HX90", kernel=kernel, boot_sha256=summary["boot_sha256"],
                    fixed_sha256=summary["fixed_sha256"], clocksource="hpet", controller=[0],
                    isolated=hx90.WORKERS, smt="0", policies={str(c): hx90.TARGET for c in hx90.CPUS})
    require(encode(summary) == encode(expected), "wrong machine settings")


def machine_summary(before, after):
    settings = fixed(before)
    require(encode(settings) == encode(fixed(after)), "environment drift")
    summary = dict(product=settings["product"], kernel=settings["kernel"], boot_sha256=settings["boot"],
                   fixed_sha256=digest(settings), clocksource=settings["clocksource"], controller=settings["affinity"],
                   isolated=settings["isolated"], smt=settings["smt_active"],
                   policies={cpu: {k: v[k] for k in hx90.TARGET} for cpu, v in settings["policies"].items()})
    check_machine(summary)
    return summary


def recheck_clocks(root, cal, samples):
    rows = [s["row"] for s in samples if s["job"]["mode"] == "all"]
    for offset in range(0, len(rows), 64):
        batch = [[[w["calls"] for w in r["per_worker"]], r["traces"]] for r in rows[offset:offset+64]]
        child = subprocess.run([root/"normal/bin/ordered/read_graph", "check-clocks"],
                               input=runner.packed([cal, batch]), capture_output=True, timeout=120)
        require(child.returncode == 0 and not child.stdout and not child.stderr,
                f"clock replay failed at batch offset {offset}: {child.stderr[:500]}")


def collect(root, output, inputs, blocks, layouts, overrides):
    require(os.sched_getaffinity(0) == {0} and runner.PASS_FDS, "pin and lock the controller on CPU 0")
    require(not os.path.lexists(output), "output already exists")
    build = identity(root)
    config = plan(read_inputs(inputs), blocks, layouts, overrides)
    schedule = list(jobs(config))
    before = environment()
    fixed(before)
    cal = preflight(root, before)
    before = dict(before, boot=digest(before["boot"]))
    calibration = runner.packed(cal)
    remaining = Counter((job["block"], job["layout"]) for job in schedule)
    output.parent.mkdir(parents=True, exist_ok=True)
    data = dict(build=build, config=config, samples=[], cal=cal)
    sample, child, after = None, None, None
    try:
        for job in schedule:
            layout = job["layout"]
            sample = dict(job=job, sources=[])
            exe = root/layout/"bin/ordered/read_graph"
            require(file_hash(exe) == build["link"]["outputs"][layout], "replay binary changed")
            cmd = [exe, inputs/f"{job['case']}.bin", job["arm"], job["mode"], str(job["rounds"])]
            sample["sources"].append(source())
            require(sample["sources"] == ["hpet"], "wrong initial clocksource")
            sample["start"] = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
            try:
                child = subprocess.run(cmd, input=calibration if job["mode"] == "all" else None,
                                       capture_output=True, timeout=120, pass_fds=runner.PASS_FDS)
            finally:
                sample["end"] = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
                sample["sources"].append(source())
            require(sample["sources"][-1] == "hpet", "clocksource changed")
            require(child.returncode == 0 and not child.stderr, f"failed replay {job}: {child.stderr[:500]}")
            sample["row"] = decode(child.stdout)
            check(job, sample["row"], config["inputs"], sample["start"], sample["end"], cal)
            data["samples"].append(sample)
            sample, child = None, None
            key = job["block"], layout
            remaining[key] -= 1
            if not remaining[key]:
                print(f"block {key[0]}/{blocks} {layout}  {len(data['samples'])}/{len(schedule)}", flush=True)
        env = environment()
        after = dict(env, boot=digest(env["boot"]))
        data["environment"] = machine_summary(before, after)
        publish(output, root, inputs, data, before, after)
    except Exception as error:
        # Preserve even a rejected clock trace. A failed run never becomes a resumable schedule.
        result = child if child is not None else error
        failure = dict(data, failed=sample, error=str(error), before=before, after=after,
                       returncode=getattr(result, "returncode", None))
        for name in ("stdout", "stderr"):
            raw = getattr(result, name, None) or b""
            failure[name] = raw.decode(errors="backslashreplace") if isinstance(raw, bytes) else raw
        with tempfile.NamedTemporaryFile(dir=output.parent, prefix=output.name+".failed-",
                                         suffix=".json.gz", delete=False) as file:
            file.write(gzip.compress(runner.packed(seal(failure)), mtime=0))
        error.add_note(f"Rejected replay saved in {file.name}")
        raise


def publish(output, root, inputs, data, before, after):
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        stage = Path(tmp)
        runner.seal(stage/"machine.gz", [before, after])
        data["machine_sha256"] = file_hash(stage/"machine.gz")
        runner.publish(stage/"samples.json.gz", gzip.compress(runner.packed(seal(data)), mtime=0))
        for name, content in report(data["config"], data["samples"], data["cal"]).items():
            runner.publish(stage/name, content)
        verify(stage, root)
        manifest = data["config"]["inputs"]["manifest"]
        require(encode(decode((inputs/"manifest.json").read_bytes())) == encode(manifest)
                and all(file_hash(inputs/f"{name}.bin") == spec["sha256"]
                        for name, spec in manifest["cases"].items()), "captures changed")
        require(not os.path.lexists(output), "output already exists")
        stage.rename(output)


def verify(directory, root=None, inputs=None, out=None):
    data = unseal(decode(gzip.decompress((directory/"samples.json.gz").read_bytes())))
    require(set(data) == {"build", "config", "samples", "cal", "environment", "machine_sha256"}
            and sha256(data["machine_sha256"]), "invalid replay metadata")
    check_build(unseal(data["build"]))
    check_machine(data["environment"])
    if root is not None:
        require(data["build"] == identity(root), "wrong release")
    if inputs is not None:
        require(encode(data["config"]["inputs"]) == encode(read_inputs(inputs)), "different captures")
    machine = directory/"machine.gz"
    if root is not None or machine.exists():
        require(file_hash(machine) == data["machine_sha256"], "wrong machine record")
        before, after = runner.read(machine)
        require(encode(machine_summary(before, after)) == encode(data["environment"]), "wrong environment")
    reports = report(data["config"], data["samples"], data["cal"])
    if root is not None:
        recheck_clocks(root, data["cal"], data["samples"])
    for name, content in reports.items():
        path = directory/name
        if out is None or path.exists():
            require(content == path.read_bytes(), f"different {name}")
    if out is not None:
        out.mkdir(parents=True)
        for name, content in reports.items():
            runner.publish(out/name, content)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(required=True, dest="operation")
    build = commands.add_parser("build")
    build.add_argument("directory", type=Path)
    for name in ("collect", "verify"):
        command = commands.add_parser(name)
        command.add_argument("directory", type=Path)
        command.add_argument("--release", type=Path, required=name == "collect")
        command.add_argument("--inputs", type=Path, required=name == "collect")
        if name == "collect":
            command.add_argument("--blocks", type=int, choices=(1, 2, BLOCKS), default=BLOCKS)
            command.add_argument("--layouts", nargs="+", choices=LAYOUTS, default=LAYOUTS)
            command.add_argument("--rounds", nargs="+", default=[], metavar="INPUT=COUNT")
        else:
            command.add_argument("--out", type=Path, help="rebuild both CSVs into a new directory")
    args = cli.parse_args()
    if args.operation == "build":
        compile_graph(args.directory.resolve())
    elif args.operation == "collect":
        if "STM_STUDY_ROOT" in os.environ:
            runner.MEASUREMENT_LOCK = Path(os.environ["STM_STUDY_ROOT"]).resolve()/runner.MEASUREMENT_LOCK
        with runner.measurement_lock():
            collect(args.release.resolve(), args.directory, args.inputs, args.blocks, args.layouts, args.rounds)
    else:
        verify(args.directory, args.release, args.inputs, args.out)


if __name__ == "__main__":
    main()
