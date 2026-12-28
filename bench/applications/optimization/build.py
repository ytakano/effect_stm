"""Freeze each release executable alongside its compiler, dependency and source evidence."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile

from ..local import audit
from ..local.matrix import SS_VARIANTS
from ..records import decode, file_hash, require, seal, unseal
from ..runner import capture, save
from .control import CONFIGS

HERE = Path("bench/applications/optimization")
LOCAL = Path("bench/applications/local/Cargo.toml")
METER = LOCAL.parent.parent/"instruments/Cargo.toml"
TARGET = Path("target/local-opt")
INDEX = {"none": [], "slot": ["ss-index-slot"], "group": ["ss-index-group"],
         "both": ["ss-index-both"], "hints": ["ss-index"]}
FORBIDDEN = re.compile(rb"stm[-_](?:reference|ir|compiler|macros|conformance|fixtures)\b")


def flags(variant, prefix=""):
    reread, index = SS_VARIANTS[variant]
    return [prefix + f for f in (["ss-reread"] if reread else []) + INDEX[index]]


def sources():
    files = [Path("Cargo.toml"), Path("Cargo.lock"), HERE/"protocol.md"]
    for manifest in [LOCAL, METER, *sorted(Path("crates").glob("*/Cargo.toml"))]:
        base = manifest.parent
        files += [manifest, *(base/"src").rglob("*.rs")]
        files += [base/p for p in ("Cargo.lock", "build.rs") if (base/p).is_file()]
    files += [Path("crates/stm-bench/examples/ss_search.rs"),
              *Path("crates/stm-bench/examples/ss_search").glob("*.rs")]
    files += [p for p in Path("bench/stamp/inputs").rglob("*") if p.is_file()]
    return audit.hashes(files)


def origin():
    return dict(sources=sources(), revision=capture("git", "rev-parse", "HEAD"),
                rustc=capture("rustc", "+stable", "-Vv"), cargo=capture("cargo", "+stable", "-V"),
                env={k: os.getenv(k) for k in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
                     "RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER")})


def freeze(root):
    path = root/"source.json"
    snapshot = root/"source.tar.gz"
    actual = origin()
    if path.exists():
        previous = unseal(decode(path.read_bytes()))
        require(previous["origin"] == actual and previous["archive"] == file_hash(snapshot),
                "source or build environment changed")
    else:
        with tarfile.open(snapshot, "x:gz") as out:
            for name in actual["sources"]:
                out.add(name, name, recursive=False)
        save(path, seal(dict(origin=actual, archive=file_hash(snapshot))))
    return file_hash(path)


def command(directory, label, args, full_output=None):
    with (directory/"commands.txt").open("a") as log:
        print(subprocess.list2cmdline([str(a) for a in args]), file=log)
    output = full_output or (directory/(label+".log"))
    with output.open("wb") as out:
        subprocess.run(args, stdout=out, stderr=subprocess.STDOUT, check=True)
    return output


def local(directory, variant, counts):
    name = "local-counts" if counts else "local-search"
    opts = ["--locked", "--manifest-path", LOCAL]
    features = flags(variant) + (["counts"] if counts else [])
    if features:
        opts += ["--features", ",".join(features)]
    dest = TARGET/"build-local"
    def cargo(sub, *args):
        return command(directory, name+"-"+sub, ["cargo", "+stable", sub, *opts, *args])
    cargo("clippy", "--target-dir", dest, "--all-targets", "--", "-D", "warnings")
    for profile in [[], ["--release"]]:
        label = name + ("-test-release" if profile else "-test-debug")
        command(directory, label, ["cargo", "+stable", "test", *opts, "--target-dir", dest, *profile])
    tree = cargo("tree", "--edges", "normal,no-proc-macro")
    enabled = command(directory, name+"-features", ["cargo", "+stable", "tree", *opts, "--edges", "features"])
    require('stm-backends feature "version64"' in enabled.read_text() and not
            re.search('stm-backends feature "(version32|test-hooks)"', enabled.read_text()), "wrong features")
    link = directory/(name+".map")
    cargo("rustc", "--target-dir", dest, "--release", "--bin", "local-search",
          "--", "-C", f"link-arg=-Wl,-Map={link.resolve()}")
    exe = directory/name
    shutil.copy2(dest/"release/local-search", exe)
    nm = command(directory, name+"-symbols", ["nm", "-C", exe])
    asm = command(directory, name+"-disassembly", ["objdump", "-Cd", exe])
    for path in (tree, link, nm, asm):
        require(path.stat().st_size and not FORBIDDEN.search(path.read_bytes()), f"runtime dependency in {path}")
    adjustments = audit.dispatch_frames(asm.read_text())
    require(max(adjustments.values()) < 65536, "large stack adjustment in dispatcher")
    return adjustments


def bench(directory, variant, stamp, cpu=None, *, target=None, extra=None):
    name = "stm-bench" if stamp else "ss_search"
    options = flags(variant, "stm-backends/") if extra is None else extra
    features = ["stamp" if stamp else "explicit-layout", "version-groups", *options]
    # STAMP needs the matching linker map, which Cargo only emits while relinking.
    dest = target or TARGET/("stamp-"+variant if stamp else "build-search")
    args = ["cargo", "+stable", "build", "--release", "--locked", "-p", "stm-bench",
            "--target-dir", dest, "--features", ",".join(features)]
    if cpu is not None:
        args = ["taskset", "-c", str(cpu), *args]
    command(directory, name, args + ["--bin" if stamp else "--example", name])
    if stamp:
        shutil.copy2(dest/"release/stm-bench.map", directory/"stm-bench.map")
    shutil.copy2(dest/"release"/(name if stamp else "examples/"+name), directory/name)


def compile_variant(root, variant, sha, stamp):
    directory = root/"bin"/variant
    bench(directory, variant, False)
    frames = {mode: local(directory, variant, mode == "counts") for mode in ("normal", "counts")}
    stamp.result()
    command(directory, "sizes", ["size", "-A", *[directory/b for b in ("stm-bench", "ss_search", "local-search")]])
    require(freeze(root) == sha, "source changed while building")
    hashes = {p.name: file_hash(p) for p in directory.iterdir()}
    save(directory/"build.json", seal(dict(variant=variant, source=sha, frames=frames, artifacts=hashes)))
    print(variant, hashes["local-search"], hashes["stm-bench"], flush=True)


def build(root, variants, cpus):
    root.mkdir(parents=True, exist_ok=True)
    sha = freeze(root)
    dest = TARGET/"build-local"
    if not (root/"bin/app-measure").exists():
        (root/"bin").mkdir(exist_ok=True)
        command(root/"bin", "app-measure", ["cargo", "+stable", "build", "--release", "--locked",
                "--manifest-path", METER, "--target-dir", dest, "--bin", "app-measure", "--features", "nix"])
        shutil.copy2(dest/"release/app-measure", root/"bin/app-measure")
        save(root/"bin/meter.json", seal(dict(source=sha, binary=file_hash(root/"bin/app-measure"))))
    require(len(cpus) == len(variants), "one build CPU per STAMP configuration")
    with ThreadPoolExecutor(max_workers=len(cpus)) as pool:
        builds = {}
        for name, cpu in zip(variants, cpus, strict=True):
            directory = root/"bin"/name
            directory.mkdir(parents=True, exist_ok=True)
            require(not (directory/"build.json").exists(), "refusing to replace a sealed binary")
            builds[name] = pool.submit(bench, directory, name, True, cpu)
        for name, stamp in builds.items():
            compile_variant(root, name, sha, stamp)


def binaries(root, variants, *, complete=False):
    sha = file_hash(root/"source.json")
    snapshot = unseal(decode((root/"source.json").read_bytes()))
    require(snapshot["archive"] == file_hash(root/"source.tar.gz"), "source archive changed")
    programs = root/"bin"
    meter = unseal(decode((programs/"meter.json").read_bytes()))
    require(meter == dict(source=sha, binary=file_hash(programs/"app-measure")), "wrong meter")
    result = {}
    for v in sorted(set(variants)):
        directory = programs/v
        record = unseal(decode((directory/"build.json").read_bytes()))
        require(record["variant"] == v and record["source"] == sha, "inconsistent build")
        keys = ("ss_search", "local-search", "local-counts", "stm-bench")
        for name in (record["artifacts"] if complete else keys):
            require(Path(name).name == name and file_hash(directory/name) == record["artifacts"][name],
                    f"wrong artifact {v}/{name}")
        result[v] = {k: record["artifacts"][k] for k in keys}
    return dict(meter=meter, builds=result)


def seal_exploration(root, source):
    directory = root/"explore"
    hashes = {}
    for variant in CONFIGS:
        digest = file_hash(directory/variant)
        require(digest == file_hash(directory/("build-"+variant)/"ss_search"), "changed control program")
        hashes[variant] = digest
    require(freeze(root) == source, "exploration sources changed")
    save(directory/"build.json", seal(dict(source=source, builds=hashes)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--build-cpus", nargs=3, type=int, default=[4, 6, 8])
    parser.add_argument("--explore", action="store_true")
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    variants = ["baseline", "reread", "index"]
    if args.explore:
        directory = args.root/"explore"
        directory.mkdir(parents=True)
        source = freeze(args.root)
        for v in CONFIGS:
            stage = directory/("build-"+v)
            stage.mkdir()
            bench(stage, v, False)
            shutil.copy2(stage/"ss_search", directory/v)
        seal_exploration(args.root, source)
        return
    if not args.verify:
        build(args.root, variants, args.build_cpus)
    print(binaries(args.root, variants, complete=True))


if __name__ == "__main__":
    main()
