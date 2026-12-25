"""Check public SS-STM consumer sizes, stack watermarks and Cargo wall time."""

import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
OPTIONS = {"off": ["--no-default-features"], "opt-out": ["--features", "opt-out"], "default": []}
KINDS = ("fixed", "growable")
FIELDS = (
    "read_bound", "write_bound", "store", "context", "scratch", "manager", "runtime",
    "initial", "segment", "maximum", "worker", "wait_worker", "delegate_worker",
    "issuer", "coordination_heap",
)
PHASES = ("init", "worker", "first_append", "snapshot", "second_append", "suspend",
          "resume", "register", "submit")
SECTIONS = ("text", "rodata", "data", "bss")


def require(test, message):
    if not test:
        raise ValueError(message)


def output(*args):
    return subprocess.check_output(args, text=True, cwd=ROOT).strip()


def build(project, target, mode, clean):
    flags = ["cargo", "+stable", "build", "--release", "--frozen", "--bins",
             "--message-format=json-render-diagnostics", *OPTIONS[mode]]
    environment = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_INCREMENTAL="0")
    started = time.monotonic_ns()
    stream = subprocess.check_output(flags, cwd=project, text=True, env=environment)
    elapsed = time.monotonic_ns() - started
    bins = set()
    libraries = set()
    for line in stream.splitlines():
        item = json.loads(line)
        if item["reason"] != "compiler-artifact":
            continue
        name = item["target"]["name"]
        if item["target"]["kind"] == ["bin"]:
            require(not item["fresh"], f"consumer {name} was not compiled")
            bins.add(name)
        else:
            require(item["fresh"] != clean, f"unexpected cache status for {name}")
            libraries.add(name)
    require(bins == set(KINDS) and {"effect_stm", "stm_compiler"} <= libraries, "missing artifact")
    return elapsed


def layout(binary, mode):
    row = output(binary)
    backend, *values = row.split(",")
    expected = "ss-stm-grouped-64" if mode == "default" else "ss-stm-64"
    require(backend == expected, f"{binary} selected {backend}, expected {expected}")
    sizes = dict(zip(FIELDS, map(int, values), strict=True))
    grow = binary.name == "growable"
    for key, value in sizes.items():
        require(value > 0 if grow or key not in ("manager", "segment") else value == 0, key)
    require(sizes["maximum"] == sizes["initial"] + 2 * sizes["segment"], "budget mismatch")
    return row, dict(backend=backend, **sizes)


def sections(binary):
    lines = output("size", "-A", binary)
    values = {}
    for line in lines.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[0] in {"." + name for name in SECTIONS}:
            values[parts[0][1:]] = int(parts[1])
    require(set(values) == set(SECTIONS) and min(values.values()) > 0, "missing ELF sections")
    return values


def stack(binary, row):
    log = output("gdb", "-nx", "-batch", "-x", HERE / "watermark.gdb", binary)
    phases = [line.split(",")[1:] for line in log.splitlines() if line.startswith("stack,")]
    require([name for name, _ in phases] == list(PHASES), "incomplete stack probe")
    require(log.splitlines().count("row," + row) == 1, "GDB layout mismatch")
    return {"stack_" + name: int(n) for name, n in phases}


def prepare(project):
    project.mkdir()
    manifest = (HERE / "consumer/Cargo.toml").read_text()
    manifest = manifest.replace('"../../../../crates/effect-stm"', json.dumps(str(ROOT / "crates/effect-stm")))
    (project / "Cargo.toml").write_text(manifest)
    for file in ("Cargo.lock", "probe.rs", "fixed.rs", "growable.rs"):
        (project / file).write_bytes((HERE / "consumer" / file).read_bytes())


def edit(project):
    for kind in KINDS:
        path = project / f"{kind}.rs"
        source = path.read_text()
        require(source.count("read(count) + 1);") == 1, "missing DSL operation")
        path.write_text(source.replace("read(count) + 1);", "read(count) + 1 + 0);"))


def write(path, rows):
    with path.open("x", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=rows[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def summarize(times):
    require(len(times) == 5 * len(OPTIONS), "unexpected trial count")
    rows = []
    for mode in OPTIONS:
        data = [r for r in times if r["mode"] == mode]
        require(sorted(r["trial"] for r in data) == [1, 2, 3, 4, 5], "incomplete trials")
        result = dict(mode=mode)
        for field in ("clean_ns", "edit_ns"):
            sample = [r[field] for r in data]
            require(min(sample) > 0, "invalid elapsed time")
            for statistic in (min, statistics.median, max):
                result[f"{field}_{statistic.__name__}"] = statistic(sample)
        rows.append(result)
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--smoke", action="store_true", help="one default build pair without statistics")
    args = parser.parse_args()
    root = args.out.resolve()
    root.mkdir(parents=True, exist_ok=False)
    output("git", "diff", "HEAD", "--exit-code", "--quiet")
    revision = output("git", "rev-parse", "HEAD")
    metadata = dict(revision=revision, rustc=output("rustc", "+stable", "-vV"),
                    cpus=sorted(os.sched_getaffinity(0)), smoke=args.smoke)
    (root / "environment.json").write_text(json.dumps(metadata, indent=2) + "\n")
    times = []
    layout_rows = {}
    for trial in range(1, 2 if args.smoke else 6):
        rotation = list(OPTIONS)
        offset = (trial - 1) % len(rotation)
        order = ["default"] if args.smoke else rotation[offset:] + rotation[:offset]
        for rank, mode in enumerate(order, 1):
            print(f"trial {trial}   {mode}", flush=True)
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                project = Path(scratch) / "consumer"
                target = Path(scratch) / "target"
                prepare(project)
                clean = build(project, target, mode, True)
                samples = {}
                for kind in KINDS:
                    binary = target / "release" / kind
                    row, fields = layout(binary, mode)
                    samples[kind] = row
                    key = mode, kind
                    result = dict(mode=mode, kind=kind, **fields, **sections(binary))
                    if trial == 1:
                        metadata[f"{mode}_{kind}"] = hashlib.sha256(binary.read_bytes()).hexdigest()
                        layout_rows[key] = {**result, **stack(binary, row)}
                    else:
                        require(all(layout_rows[key][k] == v for k, v in result.items()),
                                f"layout or section sizes changed for {key}")
                edit(project)
                changed = build(project, target, mode, False)
                for kind in KINDS:
                    row, _ = layout(target / "release" / kind, mode)
                    require(row == samples[kind], "DSL edit changed probe layout")
                times.append(dict(trial=trial, rank=rank, mode=mode, clean_ns=clean, edit_ns=changed))
                with (root / "trials.jsonl").open("a") as stream:
                    json.dump(dict(timing=times[-1], binaries=[layout_rows[mode, k] for k in KINDS]), stream)
                    stream.write("\n")
                print(times[-1], flush=True)
    output("git", "diff", "HEAD", "--exit-code", "--quiet")
    require(output("git", "rev-parse", "HEAD") == revision, "revision changed during measurement")
    if not args.smoke:
        write(root / "builds.csv", times)
        write(root / "compile.csv", summarize(times))
    write(root / "resources.csv", list(layout_rows.values()))
    (root / "environment.json").write_text(json.dumps(metadata, indent=2) + "\n")


if __name__ == "__main__":
    main()
