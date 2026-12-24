"""Build and audit the isolated D5a/WM3a binaries. Run at the repository root."""
import argparse
import difflib
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
WM = Path("verification/weak-memory")


def load(path):
    spec = importlib.util.spec_from_file_location(path.stem, ROOT / path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


g05 = load(Path("bench/g05.py"))
wm2 = load(WM / "variants/run.py")
POOL = ("baseline", "global", "tl2", "norec")
IDS = (*POOL, "dctl", "dcotl", "2plsf-release", "multiverse")
COMMAND = ["cargo", "+stable", "build", "--release", "--locked", "-p", "stm-bench"]
EXTRA = (Path("bench/evaluation/main.toml"), Path("bench/evaluation/pool.toml"))
EVIDENCE = [*g05.EVIDENCE, "inputs.json", "candidate.patch", "cargo.jsonl"]
MODULES = ("shared", "shared::measured", "explicit::fixedlist_transactions::fixedlist",
           "explicit::seglist_transactions::seglist")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def checksum(record):
    return digest(json.dumps(record, sort_keys=True, separators=(",", ":")).encode())


def write(path, value):
    with path.open("x") as out:
        json.dump(value, out, sort_keys=True, indent=2)
        out.write("\n")


def wm2_records():
    proofs = ["README.md", "locks.md", "segments.md", "owner/README.md", "sequence/README.md",
              "variants/README.md", "variants/run.py", "genmc/README.md"]
    paths = [WM / file for file in proofs]
    paths.extend(p.relative_to(ROOT) for p in (ROOT / wm2.SRC).rglob("*.rs"))
    return {str(p): g05.sha256(ROOT / p) for p in paths}


def specification(candidate, diagnostic):
    if candidate not in (POOL if diagnostic else IDS):
        raise ValueError(f"unavailable candidate {candidate} (diagnostic={diagnostic})")
    records = wm2_records()
    if checksum(records) != "254bf87e089706b71e888eb4e226a16fd380f6ea39078193e8b4c57f35af60ce":
        raise ValueError("WM2 evidence, patch generator or backend changed; review eligibility")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    features = "pool-evaluation,version32" + (",diagnostic" if diagnostic else "")
    widths = [32] if candidate in ("dctl", "dcotl") else [32, 64]
    return dict(candidate=candidate, diagnostic=diagnostic, revision=revision,
                command=[*COMMAND, "--features", features, "--message-format=json-render-diagnostics"],
                environment={"STM_COMPARISON_ID": candidate},
                wm2=records, store=wm2.BACKENDS.get(candidate), widths=widths,
                order="Release" if candidate != "baseline" else "SeqCst", fences=[])


def inputs(root):
    files = {k: v for k, v in wm2.fingerprint(root)["files"].items() if k.endswith((".rs", ".toml", ".lock"))}
    files.update({str(p): g05.sha256(root / p) for p in EXTRA})
    return files


def changes(candidate):
    sources = {p.relative_to(ROOT): p.read_text() for p in (ROOT / wm2.SRC).rglob("*.rs")}
    patch = wm2.patch(candidate, sources) if candidate != "baseline" else {}
    diff = "".join(line for path, content in patch.items() for line in difflib.unified_diff(
        sources[path].splitlines(True), content.splitlines(True), f"a/{path}", f"b/{path}"
    ))
    return patch, diff


def expected(candidate):
    patch, diff = changes(candidate)
    copied = inputs(ROOT)
    tested = copied | {str(p): digest(text.encode()) for p, text in patch.items()}
    return patch, diff, dict(copied=copied, tested=tested)


def expansion(work, target):
    enabled = "explicit-layout,free-list,indexed,bitmap,worker-free-list,hierarchical-bitmap"
    cmd = ["cargo", "+stable", "expand", "--locked", "--release", "-p", "stm-workloads",
           "--features", enabled, "--target-dir", str(target)]
    return "".join(f"// {module}\n" + subprocess.check_output([*cmd, module], cwd=work, text=True)
                   for module in MODULES)


def folder(root, candidate, diagnostic):
    return root.resolve() / ("diagnostic" if diagnostic else "normal") / candidate


SMOKE = {"CARGO_PROFILE_RELEASE_OPT_LEVEL": "1", "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "256",
         "CARGO_PROFILE_RELEASE_INCREMENTAL": "true"}


def disassemble(out, smoke):
    binary = out / "stm-bench"
    with (out / "disassembly.txt").open("wb") as log:
        if not smoke:
            subprocess.run(["objdump", "-Cd", binary], stdout=log, check=True)
            return
        # Only smoke builds may omit callees. Merge nearby entries to avoid
        # starting a separate objdump process per monomorphization.
        symbols = g05.entries((out / "symbols.txt").read_text(),
                              r"([0-9a-f]+) +([0-9a-f]+) +[tT] +", segment=True)
        ranges = []
        for address, size in sorted(symbols.values()):
            if not ranges or address - ranges[-1][1] > 65536:
                ranges.append([address, address + size])
            else:
                ranges[-1][1] = max(ranges[-1][1], address + size)
        for start, end in ranges:
            subprocess.run(["objdump", "-Cd", f"--start-address={start}", f"--stop-address={end}",
                            binary], stdout=log, check=True)


def build(root, ids, diagnostic, smoke, cache=None):
    if len(set(ids)) != len(ids):
        raise ValueError("duplicate candidate")
    specs = [specification(name, diagnostic) for name in ids]
    for key, value in os.environ.items():
        if value and (key.startswith("CARGO_PROFILE_RELEASE_") or key in {
                "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_TARGET", "CARGO_BUILD_DIR",
                "CARGO_BUILD_BUILD_DIR", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"}):
            raise ValueError(f"unset {key} before building")
    with tempfile.TemporaryDirectory(prefix="stm-wm3-") as temporary:
        work = Path(temporary)
        # Give build.rs a stable HEAD without changing the original checkout.
        subprocess.run(["git", "clone", "--quiet", "--no-checkout", "--local", "--shared",
                        ROOT, work], check=True)
        for path in ("Cargo.toml", "Cargo.lock", *EXTRA):
            (work / path).parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(ROOT / path, work / path)
        shutil.copytree(ROOT / "crates", work / "crates")
        target = work / "target"
        if cache is not None:
            if not smoke:
                raise ValueError("only --smoke accepts a reusable cache")
            target = cache.resolve() / ("diagnostic" if diagnostic else "normal")
            # Cargo fingerprints may refer to a previous temporary copy.
            for path in (work / "crates").rglob("*.rs"):
                path.touch()
        profile = SMOKE if smoke else {}
        env = dict(os.environ, GIT_DIR=str(work / ".git"), CARGO_TARGET_DIR=str(target), **profile)
        # Only the backends change. Workloads and their macro expansions are identical.
        expanded = expansion(work, target)
        for spec in specs:
            candidate = spec["candidate"]
            out = folder(root, candidate, diagnostic)
            out.mkdir(parents=True)
            patch, diff, record = expected(candidate)
            if inputs(work) != record["copied"]:
                raise ValueError("baseline source changed")
            for path, text in patch.items():
                (work / path).write_text(text)
            write(out / "inputs.json", record)
            (out / "candidate.patch").write_text(diff)
            if inputs(work) != record["tested"]:
                raise ValueError("unexpected patched sources")
            print(candidate, *spec["command"], flush=True)
            with (out / "cargo.jsonl").open("wb") as log:
                subprocess.run(spec["command"], stdout=log, cwd=work, env=env | spec["environment"],
                               check=True)
            artifact = g05.check_messages((out / "cargo.jsonl").read_text(), diagnostic, True, pool=True)
            write(out / "artifact.json", artifact)
            binary = target / "release/stm-bench"
            if artifact["executable"] != str(binary) or inputs(work) != record["tested"]:
                raise ValueError("unexpected build output or modified sources")
            shutil.copy2(binary, out / "stm-bench")
            shutil.copyfile(binary.with_suffix(".map"), out / "link.map")
            (out / "expanded.rs").write_text(expanded)
            commands = {
                "tree.txt": ["cargo", "+stable", "tree", "--locked", "-p", "stm-bench",
                             "--edges", "normal,no-proc-macro", "--prefix", "none",
                             "--features", spec["command"][-2]],
                "symbols.txt": ["nm", "-CS", "--size-sort", binary],
            }
            for name, cmd in commands.items():
                with (out / name).open("wb") as log:
                    subprocess.run(cmd, cwd=work, stdout=log, check=True)
            disassemble(out, smoke)
            check_g05(out, diagnostic)
            manifest = inspect(out, spec, record, profile)
            write(out / "manifest.json", manifest)
            print(candidate, manifest["hashes"]["stm-bench"], flush=True)
            for path in patch:
                shutil.copyfile(ROOT / path, work / path)


def pool_source(patch):
    # Mirror POOL_SOURCE in stm-bench/build.rs. Each changed store is inside this
    # hash, so a baseline or sibling ELF cannot stand in for the patched build.
    result = hashlib.sha256()

    def append(relative, nested=False):
        path = ROOT / "crates/stm-bench" / relative
        if path.is_dir():
            for child in sorted(path.iterdir()):
                if child.is_dir() or child.suffix == ".rs":
                    append(relative / child.name, True)
        else:
            if nested:
                result.update(str(relative).encode())
            key = path.resolve().relative_to(ROOT)
            result.update(patch[key].encode() if key in patch else path.read_bytes())

    for name in ("src/pool.rs", "src/pool", "../stm-host/src", "../stm-alloc/src",
                 "../effect-stm-sync/src", "../stm-workloads/src/pool_eval.rs",
                 "../stm-backends/src", "../stm-spi/src", "../stm/src"):
        append(Path(name))
    return result.hexdigest()


def check_expansion(text):
    parts = re.split(r"^// (" + "|".join(MODULES) + ")\n", text, flags=re.M)
    if tuple(parts[1::2]) != MODULES:
        raise ValueError("missing or reordered workload expansions")
    shared, padded, fixed, segmented = parts[2::2]
    g05.check_expansion(shared, g05.TRANSACTIONS)
    g05.check_expansion(padded, g05.PADDED)
    for source, bounds in [(fixed, [43, 35, 37, 38]), (segmented, [53, 44, 44, 43])]:
        sections = re.split(r"^    pub mod (\w+) \{", source, flags=re.M)
        modules = dict(zip(sections[1::2], sections[2::2]))
        for name, k in zip(("push", "pop", "replace_pair", "sum"), bounds):
            # Check FreeList only. Ignore code for other pool policies.
            code = re.sub(r"\s+", "", modules[name])
            code = code.partition("implBounds<::stm::FreeList>{")[2].split("implBounds<", 1)[0]
            dispatch = (f"ifpolicy.instruction_budget()>={k}u32{{"
                        "self.run_inner::<false,{R},{W}>(cx,policy)}else{"
                        "self.run_inner::<true,{R},{W}>(cx,policy)}")
            if not (code.startswith(f"pubconstK:primitive::u32={k}u32;") and dispatch in code
                    and "fnrun_inner<constMETERED:primitive::bool," in code):
                raise ValueError(f"invalid FreeList expansion for {name}")


def inspect(out, spec, record, profile, known_sha=None):
    diagnostic = spec["diagnostic"]
    artifact = g05.check_messages((out / "cargo.jsonl").read_text(), diagnostic, True, pool=True)
    features = ["explicit-layout", *spec["command"][-2].split(",")]
    if (artifact != json.loads((out / "artifact.json").read_bytes())
            or artifact["features"] != sorted(features)
            or artifact["profile"]["test"] is not False
            or artifact["profile"]["opt_level"] != ("1" if profile else "3")):
        raise ValueError("wrong executable, features or release profile")
    binary = out / "stm-bench"
    elf = binary.read_bytes()
    sha = digest(elf)
    if known_sha is not None and sha != known_sha:
        raise ValueError("modified executable")
    marker = pool_source(changes(spec["candidate"])[0])
    if not elf.startswith(b"\x7fELF") or marker.encode() not in elf:
        raise ValueError("ELF does not contain expected patched POOL_SOURCE")
    info = json.loads(subprocess.check_output([binary, "variant-build"]))
    build = info["build"]
    revision = spec["revision"]
    expected_profile = {'PROFILE="release"', 'OPT_LEVEL="1"' if profile else 'OPT_LEVEL="3"'}
    if (info["candidate"] != spec["candidate"] or info["pool_source"] != marker
            or not build["conditions"].startswith(f"revision={revision}\n")
            or not expected_profile.issubset(build["conditions"].splitlines())
            or build["diagnostic"] is not diagnostic or build["version64"] is not True or build["version32"] is not True
            or build["binary_sha256"] != sha
            or not re.fullmatch("[a-f0-9]{64}", info["build_id"])):
        raise ValueError("build identity mismatch")
    widths = g05.writer_id_bits(binary, diagnostic, True, False, True)
    if widths["dctl-bounded-64"] != 64:
        raise ValueError("wrong wide writer ID")
    return dict(schema=1, spec=spec, profile=profile, build=info, pool_source=marker,
                source_sha256=checksum(record["copied"]), patched_sha256=checksum(record["tested"]),
                writer_id_bits=widths, hashes={name: g05.sha256(out / name) for name in EVIDENCE})


def segment_paths(diagnostic):
    counts = "stm_backends::diagnostics::Counts" if diagnostic else "()"
    types = ["stm_backends::global::GlobalLock"]
    types.extend(f"stm_backends::{width}{algo}::Bounded<stm_backends::atomic::Native, {counts}>"
                 for width in ("", "wide::") for algo in ("tl2", "norec"))
    fixed = "stm_workloads::explicit::fixedlist_transactions::fixedlist"
    node = "stm_workloads::explicit::seglist_transactions::seglist::Node"
    execute = "stm_bench::segment::execute"
    paths = {"stm_bench::segment::timed_window"}
    for ty in types:
        if diagnostic:
            ty = f"stm_bench::segment::diagnostic::Probe<{ty}>"
        paths.add(f"{execute}::<stm_alloc::pool::PoolStore<{ty}, 14, 2, 1, {node}>>")
        paths.add(f"{execute}::<{fixed}::Stm<stm_bench::segment::bindings::Capture<{ty}>, "
                  f"11, stm::pool::Pool<2, stm::pool::FreeList, {fixed}::Node>, {fixed}::List>>")
    return paths


def check_g05(out, diagnostic):
    tree = g05.runtime_text(out, "tree.txt")
    required = {"stm-bench", "stm", "stm-backends", "stm-spi", "stm-workloads"} | g05.POOL_CRATES
    if required - set(re.findall(r"^(\S+) v\d", tree, re.M)):
        raise ValueError("incomplete runtime dependency tree")
    check_expansion((out / "expanded.rs").read_text())
    g05.check_paths(out, diagnostic, version32=True, segment=segment_paths(diagnostic))


def approval(out, manifest):
    if manifest["profile"]:
        raise ValueError("smoke profile is ineligible for full G05")
    review = out / "review.md"
    sha = manifest["hashes"]["stm-bench"]
    notes = review.read_text().strip()
    if notes.lower() == sha or not re.search(rf"(?<![0-9a-f]){sha}(?![0-9a-f])", notes, re.I):
        raise ValueError("review notes must include the ELF SHA-256")
    if any(review.samefile(out / name) for name in [*EVIDENCE, "manifest.json"]):
        raise ValueError("review must be separate from the collected evidence")
    return dict(result="pass", binary_sha256=sha, review=notes, manifest_sha256=g05.sha256(out / "manifest.json"))


def verify(root: Path, candidate: str, diagnostic: bool) -> dict:
    spec = specification(candidate, diagnostic)
    out = folder(root, candidate, diagnostic)
    manifest = json.loads((out / "manifest.json").read_bytes())
    revision = manifest["spec"]["revision"]
    if not re.fullmatch("[a-f0-9]{40}", revision):
        raise ValueError("invalid revision")
    subprocess.run(["git", "cat-file", "-e", revision + "^{commit}"], cwd=ROOT, check=True)
    spec["revision"] = revision
    _, diff, record = expected(candidate)
    if ((out / "candidate.patch").read_text() != diff
            or json.loads((out / "inputs.json").read_bytes()) != record
            or spec != manifest["spec"] or manifest["profile"] not in ({}, SMOKE)):
        raise ValueError("variant or source mismatch")
    if inspect(out, spec, record, manifest["profile"], manifest["hashes"]["stm-bench"]) != manifest:
        raise ValueError("modified build or G05 evidence")
    build = manifest["build"]["build"]
    receipt = out / "g05.json"
    if receipt.exists() and json.loads(receipt.read_bytes()) != approval(out, manifest):
        raise ValueError("G05 receipt mismatch")
    return dict(binary=str(out / "stm-bench"), sha256=manifest["hashes"]["stm-bench"],
                revision=revision, build_id=manifest["build"]["build_id"], widths=spec["widths"],
                conditions_sha256=digest(build["conditions"].encode()), generator_id=build["generator_id"],
                source_sha256=manifest["source_sha256"], patched_sha256=manifest["patched_sha256"],
                manifest_sha256=g05.sha256(out / "manifest.json"), wm2_sha256=checksum(spec["wm2"]),
                profile="smoke" if manifest["profile"] else "release",
                g05="pass" if receipt.exists() else "smoke",
                approval_sha256=g05.sha256(receipt) if receipt.exists() else None)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("build", "verify", "approve"))
    parser.add_argument("--ids", required=True, nargs="+", choices=IDS)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--diagnostic", action="store_true")
    parser.add_argument("--cache", type=Path, help="reusable Cargo target directory for --smoke")
    parser.add_argument("--smoke", action="store_true", help="faster, ineligible for full G05")
    args = parser.parse_args()
    if args.action == "build":
        build(args.out, args.ids, args.diagnostic, args.smoke, args.cache)
        return
    if args.smoke or args.cache:
        parser.error("--smoke and --cache are build options")
    for name in args.ids:
        result = verify(args.out, name, args.diagnostic)
        if args.action == "approve":
            out = folder(args.out, name, args.diagnostic)
            check_g05(out, args.diagnostic)
            write(out / "g05.json", approval(out, json.loads((out / "manifest.json").read_bytes())))
            result = verify(args.out, name, args.diagnostic)
        print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError, KeyError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"variant: {error}") from error
