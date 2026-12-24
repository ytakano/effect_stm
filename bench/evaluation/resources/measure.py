"""Collect, verify and summarize isolated M6-3c resource measurements on Linux."""
import argparse
import csv
import itertools
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import time

from build import (BACKENDS, BATCH, HERE, RQ1, RUSTC, cases, compile_all, save, selection, settings,
                   static_source)
from elf import inspect_elf

sys.path.insert(0, str(HERE.parents[1]))
import g05

SUITES = ("normal", "controlled", "codegen", "pool")
PHASES = ("initialize", "execute")
POLICIES = ("free-list", "indexed", "bitmap", "worker-free-list", "hierarchical-bitmap")
LAYOUT = "backend,version_bits,writer_id_bits,kind,n,r,w,bytes,alignment".split(",")
TOOLS = ("nm", "readelf", "objdump", "gdb", "cargo-expand")
INPUTS = ("Cargo.lock", "Cargo.toml", "bench/g05.py", "bench/evaluation/pool_stack.gdb",
          "crates/stm-bench/src/controlled/measure/engines.rs",
          "crates/stm-bench/src/codegen/bodies/handwritten.rs")
CASE_FILES = ("probe", "watermark", "build.json", "selection.rs", "link.map", "sections.txt",
              "symbols.txt", "disassembly.txt", "gdb.log", "buffers.csv", "stack.csv")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def read(path):
    return json.loads(path.read_text())


def run_gdb(directory, script, binary):
    with (directory / "gdb.log").open("x") as log:
        subprocess.run(["gdb", "-nx", "-batch", "-x", script, binary],
                       cwd=directory, stdout=log, check=True)


def observe(root):
    for case in cases():
        out = root / "+".join(case)
        run_gdb(out, HERE / "watermark.gdb", out / "watermark")
    run_gdb(root, HERE.parent / "pool_stack.gdb", root / "g05/pool/stm-bench")


def inventory(root):
    result = {}
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink(), f"unexpected symlink {path}")
        if path.is_file() and path != root / "hashes.json":
            result[str(path.relative_to(root))] = g05.sha256(path)
    return result


def expected_files():
    files = {"metadata.json", "layout", "layout.csv", "layout.json", "comparison.json",
             "paired.rs", "static.rs", "gdb.log", "pool-stack.csv"}
    files.update(f"g05/{suite}/{name}" for suite in SUITES for name in (*g05.EVIDENCE, "hashes.json"))
    files.update("+".join(case) + "/" + name for case in cases() for name in CASE_FILES)
    return files


def sources():
    paths = [*map(Path, INPUTS), *HERE.glob("*.rs"), HERE / "watermark.gdb",
             *(p for p in HERE.glob("*.py") if not p.name.startswith("test_")),
             *Path("crates").rglob("*.rs"), *Path("crates").rglob("Cargo.toml")]
    return {str(p.resolve().relative_to(Path.cwd())): g05.sha256(p) for p in sorted(set(paths))}


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def collect(root):
    require(platform.system() == "Linux" and platform.machine() == "x86_64", "need x86-64 Linux")
    require(not any(os.environ.get(k) for k in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS")),
            "unset custom Rust flags")
    root.mkdir(parents=True)
    start = time.monotonic()
    rev = output("git", "rev-parse", "HEAD")
    files = sources()
    for suite in SUITES:
        opts = {} if suite == "normal" else {suite: True}
        g05.collect(root / "g05" / suite, **opts)
    compile_all(root)
    observe(root)
    require(output("git", "rev-parse", "HEAD") == rev and files == sources(),
            "source changed during measurement")
    save(root / "metadata.json", dict(revision=rev, sources=files, system=platform.platform(),
         rustc=output("rustc", "+stable", "-Vv"), cargo=output("cargo", "+stable", "-V"),
         tools={tool: output(tool, "--version").splitlines()[0]
                for tool in TOOLS},
         elapsed_seconds=time.monotonic() - start))
    save(root / "hashes.json", inventory(root))


def metadata(root):
    info = read(root / "metadata.json")
    required = {"sources", "revision", "system", "cargo", "rustc", "tools", "elapsed_seconds"}
    require(required <= info.keys(), "missing build metadata")
    files = info["sources"]
    require(re.fullmatch("[0-9a-f]{40}", info["revision"]) and
            all(info[k] for k in ("system", "cargo", "rustc")) and
            "LLVM version:" in info["rustc"] and info["elapsed_seconds"] > 0 and
            all(info["tools"].get(k) for k in TOOLS) and set(INPUTS) <= files.keys() and
            all(re.fullmatch("[0-9a-f]{64}", digest) for digest in files.values()),
            "incomplete build metadata")
    require(read(root / "comparison.json")["env"]["CODEGEN_HANDWRITTEN"] ==
            files["crates/stm-bench/src/codegen/bodies/handwritten.rs"],
            "wrong handwritten source")
    require(read(root / "layout.json")["rustc"][:len(RUSTC)] == RUSTC and
            (root / "layout").read_bytes().startswith(b"\x7fELF"), "invalid layout build")
    return info


def layout_tables(path):
    with path.open() as f:
        reader = csv.DictReader(f)
        rows = list(reader)
        require(reader.fieldnames == LAYOUT, "unexpected layout header")
    types = {**{b: "" if b == "global-try" else "32" for b in BACKENDS},
             **{b + "-64": "64" for b in BACKENDS if b != "global-try"}}
    expected = {("store", str(n), "", "") for n in (64, 256, 1024)}
    for r, w in [(8, 4), (16, 8), (17, 8), (16, 16)]:
        for kind in ("context", "scratch", "tx"):
            expected.add((kind, "1024" if kind == "tx" else "", str(r), str(w)))
    expected.add(("batch_context", "", "16", "16"))
    sizes = {}
    for row in rows:
        b, version, writer, *key, size, align = (row[k] for k in LAYOUT)
        require(b in types and types[b] == version and
                writer == (version if b.startswith(("dctl-", "dcotl-")) else ""),
                f"wrong widths in {row}")
        k = (b, *key)
        size, align = int(size), int(align)
        require(k not in sizes and tuple(key) in expected and None not in row and
                size > 0 and align > 0 and align & (align - 1) == 0 and size % align == 0,
                f"invalid or duplicate layout {row}")
        sizes[k] = size
    require(len(sizes) == len(types) * len(expected), "missing layout")
    slopes = []
    for b in types:
        for lo, hi in ((64, 256), (256, 1024)):
            delta = sizes[b, "store", str(hi), "", ""] - sizes[b, "store", str(lo), "", ""]
            require(delta > 0, "non-increasing store size")
            slopes.append(dict(backend=b, from_n=lo, to_n=hi, bytes_per_cell=delta / (hi - lo)))
    return rows, slopes


def depth(value):
    n = int(value)
    require(0 < n < 512 * 1024 - 4096, "empty or saturated watermark")
    return n


def measured_id(backend):
    # Match the physical IDs reported by layout.rs, even for logical probe names.
    if backend in ("global-try", "mutex-single", "mutex-sharded"):
        return backend
    require(backend in BACKENDS or backend == "ss-stm", "unknown resource backend")
    return backend + "-64"


def pool_table(path):
    with path.open() as f:
        reader = csv.DictReader(f)
        require(reader.fieldnames == ["backend", "policy", "operation", "phase",
                                      "touched_bytes_below_return_address"], "wrong Pool header")
        rows = list(reader)
    expected = itertools.product((*BACKENDS, "ss-stm"), POLICIES, ("steady", "grow", "trim"), PHASES)
    for row, key in zip(rows, expected, strict=True):
        require(tuple(row.values())[:-1] == key, "wrong Pool observation")
        depth(row["touched_bytes_below_return_address"])
        row["measured_id"] = measured_id(row["backend"])
    return rows


def stack_table(out, case):
    with (out / "buffers.csv").open() as f:
        (name, inputs, results), *conditions = csv.reader(f)
    require(name == "+".join(case) and int(inputs) > 0 and int(results) > 0,
            f"wrong buffers in {out}")
    with (out / "stack.csv").open() as f:
        phases = list(csv.reader(f))
    workload = case[1]
    txns = BATCH if workload == "batch" else {workload: workload}
    require(conditions == ([[v] for v in BATCH.values()] if workload == "batch" else []),
            f"wrong conditions in {out}")
    for (txn, phase), row in zip(itertools.product(txns, PHASES), phases, strict=True):
        identity, condition, label, value = row
        require((identity, condition, label) == (name, txns[txn], phase), f"wrong phase in {out}")
        yield dict(transaction=txn, phase=phase, touched_bytes=depth(value),
                   input_bytes=int(inputs), result_bytes=int(results))


def check_audits(root, revision):
    for suite in SUITES:
        folder = root / "g05" / suite
        opts = {} if suite == "normal" else {suite: True}
        require(read(folder / "hashes.json") == g05.inventory(folder), "changed G05 evidence")
        require(read(folder / "artifact.json")["features"] == g05.cargo_features(False, False, **opts),
                "wrong G05 build")
        require(f"revision={revision}\n".encode() in (folder / "stm-bench").read_bytes(),
                "wrong G05 revision")
        g05.check_paths(folder, False, **opts)
        if suite != "pool":
            symbols = (folder / "symbols.txt").read_text()
            require("probe::marker" not in symbols and "pool::engine::stack::" not in symbols,
                    "unexpected stack instrumentation")


def differences(sections, stack):
    fields = ("code", "rodata", "data", "bss", "relro_padding")
    values = {(row["workload"], row["body"]): {k: row[k] for k in fields}
              for row in sections if row["body"] != "standard"}
    for row in stack:
        if row["body"] != "standard":
            values[row["workload"], row["body"]][row["phase"]] = row["touched_bytes"]
    pairs = []
    for workload in RQ1:
        left, right = (values[workload, b] for b in ("generated", "handwritten"))
        pairs.append(dict(workload=workload, **{k: left[k] - right[k] for k in left}))
    return pairs


def verify(root):
    hashes = read(root / "hashes.json")
    require(set(hashes) == expected_files() and hashes == inventory(root),
            "incomplete or changed resource evidence")
    revision = metadata(root)["revision"]
    check_audits(root, revision)
    require(static_source((root / "paired.rs").read_text()) == (root / "static.rs").read_text(),
            "unexpected static dispatch")
    layout, slopes = layout_tables(root / "layout.csv")
    pool = pool_table(root / "pool-stack.csv")
    expected = {"+".join(c) for c in cases()}
    require({d.name for d in root.iterdir() if d.is_dir()} == expected | {"g05"},
            "unexpected resource matrix")
    sections, frames, stack = [], [], []
    for case in cases():
        name = "+".join(case)
        folder = root / name
        build = read(folder / "build.json")
        require(build["case"] == list(case) and build["cfg"] == settings(case) and
                build["rustc"][:len(RUSTC)] == RUSTC and
                (folder / "selection.rs").read_text() == selection(*case),
                f"wrong selection {name}")
        require(subprocess.check_output(["nm", "-CS", "--size-sort", "probe"], cwd=folder)
                == (folder / "symbols.txt").read_bytes(), f"wrong ELF {name}")
        sizes, symbols = inspect_elf(folder, *case)
        key = dict(zip(("backend", "workload", "body"), case, strict=True))
        key["measured_id"] = measured_id(key["backend"])
        sections.append(dict(**key, **sizes, sha256=hashes[name + "/probe"]))
        frames.extend(dict(**key, **row) for row in symbols)
        require(name.encode() in (folder / "watermark").read_bytes(), f"wrong watermark ELF {name}")
        stack.extend(dict(**key, **row, sha256=hashes[name + "/watermark"])
                     for row in stack_table(folder, case))
    return dict(layout=layout, slopes=slopes, sections=sections, frames=frames, stack=stack,
                pool=pool, rq1=differences(sections, stack))


def summarize(tables, out):
    out.mkdir(parents=True)
    for name, rows in tables.items():
        with (out / (name + ".csv")).open("x", newline="") as f:
            writer = csv.DictWriter(f, fieldnames=list(rows[0]), lineterminator="\n")
            writer.writeheader()
            writer.writerows(rows)
    with (out / "report.md").open("x") as f:
        print("# M6-3c host resources (bytes)\n", file=f)
        print("Versioned execution probes use 64-bit metadata. Match measured_id to the "
              "backend column of the two-width layout and growth tables.\n", file=f)
        print("Single worker, successful requests only. Fixed, RQ1 and I19 STM probes use one attempt. "
              "I19 touches one shard. Mutexes have no retry limit. Pool uses a limit of eight. "
              "Both RQ1 entries are noinline and require sufficient budget. "
              "Each code total includes the executable harness and Rust runtime.\n", file=f)
        print("Stack values are observed writes below the marker. "
              "Static entry estimates are in [frames.csv](frames.csv). "
              "See [pool.csv](pool.csv) for the independent Pool observations.", file=f)
        for name, title in [("rq1", "TL2 differences (generated minus handwritten)"),
                            ("slopes", "Store growth"), ("layout", "Type layouts"),
                            ("sections", "Allocated ELF sections"), ("stack", "Observed stack")]:
            rows = tables[name]
            columns = [key for key in rows[0] if key != "sha256"]
            print(f"\n## [{title}]({name}.csv)\n", file=f)
            print("| " + " | ".join(columns) + " |", file=f)
            print("|" + " --- |" * len(columns), file=f)
            for row in rows:
                print("| " + " | ".join(str(row[c]) for c in columns) + " |", file=f)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("collect").add_argument("--out", required=True, type=Path)
    commands.add_parser("verify").add_argument("root", type=Path)
    report = commands.add_parser("summarize")
    report.add_argument("root", type=Path)
    report.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    if args.command == "collect":
        root = args.out.resolve()
        collect(root)
    else:
        root = args.root.resolve()
    tables = verify(root)
    if args.command == "summarize":
        require(not args.out.resolve().is_relative_to(root), "keep the original evidence separate")
        summarize(tables, args.out)
    print("Verified", {key: len(rows) for key, rows in tables.items()})


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"resource measurement failed: {error}") from error
