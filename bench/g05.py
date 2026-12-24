"""Collect release evidence. Approve only after reviewing the saved files."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


EVIDENCE = ["artifact.json", "stm-bench", "link.map", "tree.txt", "expanded.rs",
            "disassembly.txt", "symbols.txt"]
EXECUTE = "stm_bench::measure::execute"
TRANSACTIONS = ("increment", "transfer", "read8", "bit_flip", "enqueue", "dequeue",
                "sum8", "contains8", "swap_front")
PADDED = ("enqueue", "dequeue", "contains8", "swap_front")
PADDED_MARKER = "\n// stm-workloads::shared::measured\n"
POOL_CRATES = {"stm-host", "stm-alloc", "effect-stm-sync"}


def sha256(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def inventory(out):
    return {name: sha256(out / name) for name in EVIDENCE}


def runtime_text(out, name):
    text = (out / name).read_text()
    if not text.strip():
        raise SystemExit(f"empty {name}")
    if re.search(r"stm[-_](reference|ir|macros|compiler|conformance|fixtures)\b", text):
        raise SystemExit(f"unexpected dependency or symbol in {name}")
    return text


def cargo_features(diagnostic, version64, controlled=False, pool=False, codegen=False):
    if codegen:
        if diagnostic or version64 or controlled or pool:
            raise SystemExit("codegen evaluation requires its own non-diagnostic 32-bit build")
        return ["codegen-evaluation"]
    if pool:
        if version64 or controlled:
            raise SystemExit("pool evaluation requires its own 32-bit build")
        return (["diagnostic"] if diagnostic else []) + ["explicit-layout", "pool-evaluation"]
    if controlled:
        if version64:
            raise SystemExit("controlled evaluation requires 32-bit counters")
        return (["diagnostic"] if diagnostic else []) + ["explicit-layout"]
    return (["diagnostic"] if diagnostic else []) + (["version64"] if version64 else [])


def target_root(diagnostic, version64, controlled=False, pool=False, codegen=False):
    if codegen:
        return Path("target/codegen")
    if pool:
        return Path("target/pool-diagnostic" if diagnostic else "target/pool")
    if controlled:
        return Path("target/controlled-diagnostic" if diagnostic else "target/controlled")
    if version64:
        return Path("target/version64-diagnostic" if diagnostic else "target/version64")
    return Path("target/diagnostic" if diagnostic else "target")


def executable(diagnostic, version64=False, controlled=False, pool=False, codegen=False):
    target = target_root(diagnostic, version64, controlled, pool, codegen)
    binary = target / "release/stm-bench"
    for path in (binary, binary.with_suffix(".map")):
        if path.resolve() != path.absolute():
            raise SystemExit(f"unexpected target path alias: {path}")
    return binary


def check_artifact(artifact, diagnostic, version64=False, controlled=False, pool=False, codegen=False):
    binary = executable(diagnostic, version64, controlled, pool, codegen)
    if not (
        artifact["reason"] == "compiler-artifact"
        and artifact["target"]["name"] == "stm-bench"
        and artifact["target"]["kind"] == ["bin"]
        and artifact["profile"]["test"] is False
        and artifact["profile"]["opt_level"] == "3"
        and artifact["features"] == cargo_features(diagnostic, version64, controlled, pool, codegen)
        and artifact["executable"] == str(binary.absolute())
    ):
        raise SystemExit("wrong Cargo artifact; check target, profile and selected features")
    return binary


def build(diagnostic, version64, features, target_dir, controlled=False, pool=False, codegen=False):
    for key, value in os.environ.items():
        if value and (key in {"CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_TARGET",
                             "CARGO_BUILD_DIR", "CARGO_BUILD_BUILD_DIR"}
                      or key.startswith("CARGO_PROFILE_RELEASE_")):
            raise SystemExit(f"unset {key} for the standard host release build")
    executable(diagnostic, version64, controlled, pool, codegen)  # Reject aliases before Cargo can overwrite the other build.
    result = subprocess.run(
        ["cargo", "+stable", "build", "--locked", "--release", "-p", "stm-bench",
         "--message-format=json-render-diagnostics", *features, *target_dir],
        stdout=subprocess.PIPE, check=True, text=True,
    )
    return check_messages(result.stdout, diagnostic, version64, controlled, pool, codegen)


def check_messages(messages, diagnostic, version64, controlled=False, pool=False, codegen=False):
    artifacts = []
    backend_seen = False
    layout_crates = {"stm", "stm_macros", "stm_workloads"}
    probes = {"pool-diagnostic"} if diagnostic else set()
    pool_features = {"stm_host": probes, "stm_alloc": probes | {"std"}, "effect_stm_sync": {"std"}}
    missing_pool = set(pool_features)
    for message in map(json.loads, messages.splitlines()):
        if message["reason"] != "compiler-artifact":
            continue
        name = message["target"]["name"]
        if name in {"stm", "stm_macros", "stm_workloads"}:
            if ("explicit-layout" in message["features"]) != (controlled or pool):
                raise SystemExit(f"unexpected explicit-layout setting in {name}")
            layout_crates.discard(name)
        if pool and name in pool_features:
            if set(message["features"]) != pool_features[name]:
                raise SystemExit(f"unexpected {name.replace('_', '-')} features")
            missing_pool.discard(name)
        if name == "stm_backends":
            enabled = set(message["features"])
            if "test-hooks" in enabled or ("version64" in enabled) != version64:
                raise SystemExit("unexpected stm-backends features")
            backend_seen = True
        if name == "stm-bench" and message["target"]["kind"] == ["bin"]:
            artifacts.append(message)
    if (controlled or pool or codegen) and layout_crates:
        raise SystemExit("missing layout artifacts")
    if pool and missing_pool:
        raise SystemExit(f"missing pool artifacts: {sorted(missing_pool)}")
    if not backend_seen:
        raise SystemExit("missing stm-backends artifact")
    if len(artifacts) != 1:
        raise SystemExit("expected one stm-bench executable")
    return artifacts[0]


CODEGEN_MARKER = "\n// stm-bench::codegen::bodies\n"
CODEGEN_EXECUTE = "stm_bench::codegen::engine::execute_"
ENGINE = "stm_bench::controlled::measure::engines"
ENGINE_SUFFIX = f" as {ENGINE}::Engine>::execute"


def entries(text, columns, *, lld=False, controlled=False, pool=False, segment=False):
    # LLD may expose a numeric LLVM suffix that GNU nm and objdump omit.
    # Compare the underlying name, still rejecting duplicates after normalization.
    suffix = r"(?: \(\.llvm\.[0-9]+\))?" if lld else ""
    symbol = r"<.+?" + re.escape(ENGINE_SUFFIX) if controlled else r"stm_bench::measure::execute\w*::<.+>"
    if pool:
        symbol = r"stm_bench::pool::engine::bindings::execute::<.+>"
    if not controlled and not pool:
        symbol += "|" + re.escape(CODEGEN_EXECUTE) + r"\w+"
    if segment:
        symbol += r"|stm_bench::segment::(?:execute::<.+>|timed_window)"
    pattern = re.compile(columns + "(" + symbol + ")" + suffix)
    found = {}
    for line in text.splitlines():
        if pool:
            if "stm_bench::pool::engine::bindings::execute::<" not in line:
                continue
        elif controlled:
            if ENGINE_SUFFIX not in line or ENGINE_SUFFIX + "::" in line:
                continue
        elif CODEGEN_EXECUTE not in line:
            fixed = EXECUTE in line and re.search(r"\bstm_bench::measure::execute\w*::", line)
            comparison = segment and (" stm_bench::segment::execute::<" in line
                                      or " stm_bench::segment::timed_window" in line)
            if not fixed and not comparison:
                continue
        match = pattern.fullmatch(line)
        if not match:
            raise SystemExit(f"malformed execute symbol: {line}")
        address, size, name = match.groups()
        if name in found or int(size, 16) == 0:
            raise SystemExit(f"duplicate or empty symbol: {name}")
        found[name] = (int(address, 16), int(size, 16))
    return found


def expected_paths(diagnostic, version64=False, controlled=False, pool=False, codegen=False):
    counts = "stm_backends::diagnostics::Counts" if diagnostic else "()"
    native = f"stm_backends::atomic::Native, {counts}"
    types = [
        "stm_backends::global::GlobalLock",
        f"stm_backends::tl2::Bounded<{native}>",
        f"stm_backends::norec::Bounded<{native}>",
    ]
    if not diagnostic or controlled or pool:
        types += [
            f"stm_backends::dctl::Bounded<{native}, false>",
            f"stm_backends::dctl::Bounded<{native}, true>",
            f"stm_backends::two_plsf::Bounded<{native}>",
            f"stm_backends::multiverse::Bounded<{native}>",
        ]
    if pool or (controlled and not diagnostic):
        # The demangler elides the default diagnostics parameter.
        suffix = f", {counts}" if diagnostic else ""
        types.append(f"stm_backends::ss_stm::Bounded<stm_backends::atomic::Native, stm_backends::ss_stm::History{suffix}>")
    if pool:
        if diagnostic:
            types = [f"stm_bench::pool::diagnostic::observe::Measured<{ty}>" for ty in types]
        node = "stm_workloads::explicit::pool_eval_transactions::pool_eval::Node"
        # FreeList is the default generic argument, omitted by the demangler.
        policies = [(14, ""), (14, ", stm::segmented::layout::Indexed"), (14, ", stm::pool::Bitmap"),
                    (20, ", stm::pool::WorkerFreeList<7>"), (14, ", stm::pool::HierarchicalBitmap")]
        return {f"stm_bench::pool::engine::bindings::execute::<{ty}, stm_alloc::pool::PoolStore<{ty}, "
                f"{words}, 4, 64, {node}{policy}>>" for ty in types for words, policy in policies}
    if diagnostic:
        types = [f"stm_bench::diagnostic::Measured<{ty}>" for ty in types]
    if controlled:
        batch = "stm_workloads::explicit::batch_transactions::batch::Stm"
        engines = [f"{batch}<{ty}, 1024>" for ty in types]
        engines += ["std::sync::poison::mutex::Mutex<[u32; 1024]>", f"[{ENGINE}::Shard; 8]"]
        return {f"<{ty}{ENGINE_SUFFIX}" for ty in engines}
    clocks = ("false",) if diagnostic else ("false", "true")
    paths = {f"{EXECUTE}::<{ty}, {clock}>" for ty in types for clock in clocks}
    for workload in ("bit_flip", "ring", "array_sum8", "list8"):
        paths.update(f"{EXECUTE}_{workload}::<{ty}, {clock}>"
                     for ty in types[:3] for clock in clocks)
    if version64:
        # The observer and diagnostic types remain in their original modules.
        paths |= {name.replace("stm_backends::", "stm_backends::wide::", 1)
                  for name in paths if "global::GlobalLock" not in name}
    if codegen:
        paths.update(f"{CODEGEN_EXECUTE}{workload}_{body}"
                     for workload in ("transfer", "bit_flip", "ring", "array_sum8", "list8")
                     for body in ("generated", "handwritten"))
    return paths


def check_paths(out, diagnostic, version64=False, controlled=False, pool=False, codegen=False, *, segment=()):
    options = dict(controlled=controlled, pool=pool, segment=bool(segment))
    nm = entries(runtime_text(out, "symbols.txt"), r"([0-9a-f]+) +([0-9a-f]+) +[tT] +", **options)
    lld = entries(runtime_text(out, "link.map"),
                  r" *([0-9a-f]+) +[0-9a-f]+ +([0-9a-f]+) +[0-9]+ +", lld=True, **options)
    if not nm or nm != lld:
        raise SystemExit("missing or stale LLD map (check stm-bench link flags)")
    # Require the exact backend and clock matrix for each workload family.
    if not controlled and not pool and any(
        ("stm_bench::diagnostic::Measured<" in name) != diagnostic for name in nm if name not in segment
    ):
        raise SystemExit("wrong build in execute symbols")
    unexpected = set(nm) ^ (expected_paths(diagnostic, version64, controlled, pool, codegen) | set(segment))
    if unexpected:
        raise SystemExit(f"unexpected execute coverage: {sorted(unexpected)}")
    # objdump may pick only one label for aliased functions.
    labels = re.findall(r"^([0-9a-f]+) <.+>:$", runtime_text(out, "disassembly.txt"), re.M)
    if {addr for addr, _ in nm.values()} - {int(label, 16) for label in labels}:
        raise SystemExit("missing execute disassembly")


def check_attempts(name, code, paired):
    # The generated attempt loops have no strings or comments containing braces.
    # Require the loops to differ only in the statically selected body.
    loops = []
    for suffix in (("", "_handwritten") if paired else ("",)):
        if code.count(f"fnbody{suffix}<") != 1:
            raise SystemExit(f"missing or duplicate body for {name}")
        start = f"fnrun_inner{suffix}<"
        params = r"constR:__p::usize,constW:__p::usize,constM:__p::bool,?>"
        if code.count(start) != 1 or not re.search(start + params, code):
            raise SystemExit(f"missing or duplicate attempt loop for {name}")
        # rustfmt may wrap only the longer signature and add a trailing comma.
        method = code.split(start)[1]
        loop = method[method.find("{"):]
        depth = 0
        for i, char in enumerate(loop):
            if char == "{":
                depth += 1
            elif char == "}":
                depth -= 1
                if depth == 0:
                    break
        else:
            raise SystemExit(f"incomplete attempt loop for {name}")
        call = f"self.body{suffix}(&muttx)"
        if not re.search(r"letmuttx=__c::Tx::<_,M,?>::begin\(&mutattempt,db,policy\);", loop[:i]):
            raise SystemExit(f"wrong metering mode in attempt loop for {name}")
        if loop[:i].count(call) != 1:
            raise SystemExit(f"wrong body in attempt loop for {name}")
        loops.append(loop[:i].replace(call, "BODY"))
    if paired and loops[0] != loops[1]:
        raise SystemExit(f"mismatched attempt loops for {name}")


def check_entry(name, code, entry, required):
    # The explicit-layout signatures also contain const arguments {N}, {R}, {W}.
    signature = rf"(pub)?fn{entry}<(?:[^{{}};]|\{{[NRW]\}})*(?=\{{)"
    matches = list(re.finditer(signature, code))
    if (len(matches) != 1 or bool(matches[0][1]) != entry.startswith("run")
            or not code.startswith(required, matches[0].end())):
        raise SystemExit(f"invalid budget dispatch for {name}::{entry}")


def check_expansion(source, expected, *, paired=False):
    # Check complete bodies, including the early return for closed stores.
    # The two paired callers must share the original metered fallback.
    admission = ("{if::stm::retry::Admission::closed(&self.db.1){return__c::Report{"
                 "result:__r::Err(__c::Failure::Stm(::stm::Fault::WouldBlock),),"
                 "attempts:0,conflicts:0,reasons:[0;5],shortage:::stm::__core::option::Option::None,};}")
    metered = "self.run_inner::<R,W,true>(cx,policy)"
    entries = {"run_metered": admission + metered + ".report}"}
    for suffix in (("", "_handwritten") if paired else ("",)):
        entries["run" + suffix] = admission + "self.request" + suffix + "(cx,policy).report}"
        entries["request" + suffix] = ("{ifpolicy.instruction_budget()>=K{self.run_inner" + suffix
                                       + "::<R,W,false>(cx,policy)}else{" + metered + "}}")
    parts = re.split(r"\bpub mod (\w+)\s*\{", source)
    found = set()
    for name, body in zip(parts[1::2], parts[2::2]):
        if name not in expected:
            continue
        code = re.sub(r"\s+", "", body)
        for entry, required in entries.items():
            check_entry(name, code, entry, required)
        if paired and name in found:
            raise SystemExit(f"duplicate paired expansion for {name}")
        check_attempts(name, code, paired)
        found.add(name)
    if set(expected) - found:
        raise SystemExit("incomplete workload expansion")


def check_layout_dispatch(name, code, k, *, segmented=False):
    report = ("SegmentedReport{result:Err(SegmentedError::Stm(Error::WouldBlock))"
              if segmented else "Report{result:Err(Error::WouldBlock)")
    check_entry(name, code, "run", "{if::stm::retry::Admission::closed(&self.watch){return" + report
                + ",attempts:0,conflicts:0,};}self.request(cx,policy).report}")
    check_entry(name, code, "request", "{ifpolicy.instruction_budget()>=" + str(k)
                + "u32{self.run_inner::<false,{R},{W}>(cx,policy)}else{"
                  "self.run_inner::<true,{R},{W}>(cx,policy)}}")
    args = "&muttx,&mutstate" + (",&mutterminal,_owner" if segmented else "")
    if (code.count("fnrun_inner<constMETERED:primitive::bool,") != 1
            or code.count("self.body::<") != 1
            or not re.search(r"self\.body::<\{METERED\},?>" + re.escape(f"({args})"), code)):
        raise SystemExit(f"invalid body metering for {name}")


def check_batch(source):
    bounds = {"base4": (16, 4, 1), "base8": (24, 8, 1), "read16": (36, 16, 0),
              "write16": (70, 16, 16), "base": (40, 16, 1)}
    bounds.update({f"mix{i}": (40 + 3 * i, 16, 1) for i in (64, 512, 4096, 32768)})
    modules = re.split(r"\bpub mod (\w+)\s*\{", source)
    for name, body in zip(modules[1::2], modules[2::2]):
        if name not in bounds:
            continue
        k, reads, writes = bounds.pop(name)
        code = re.sub(r"\s+", "", body)
        required = [
            f"pubconstK:primitive::u32={k}u32;",
            f"pubconstREAD_BOUND:primitive::u32={reads}u32;",
            f"pubconstWRITE_BOUND:primitive::u32={writes}u32;",
        ]
        if name.startswith("mix"):
            required.append(f"for_index0in0u32..{name[3:]}u32{{")
        if not all(part in code for part in required):
            raise SystemExit(f"invalid batch expansion for {name}")
        check_layout_dispatch(name, code, k)
    if bounds:
        raise SystemExit(f"missing batch transactions: {sorted(bounds)}")


def check_pool(source):
    expected = {"init": [36, 49, 40, 48, 34], "peek": [25] * 5}
    expected.update({f"push{i}": [74, 87, 78, 86, 72] for i in range(7)})
    expected.update({f"pop{i}": [60, 59, 63, 60, 59] for i in range(7)})
    policies = ["FreeList", "Bitmap", "HierarchicalBitmap", "WorkerFreeList<7u32>", "Indexed"]
    parts = re.split(r"\n    pub mod (\w+) \{", source)
    for name, body in zip(parts[1::2], parts[2::2]):
        if name not in expected:
            continue
        bounds = expected.pop(name)
        code = re.sub(r"\s+", "", body)
        specializations = re.split(r"implBounds<::stm::(.+?)>\{", code)
        if (specializations[1::2] != policies
                or code.count("fnrun_inner<constMETERED:primitive::bool,") != 5
                or code.count("ifpolicy.instruction_budget()") != 5):
            raise SystemExit(f"invalid pool expansion for {name}")
        for k, body in zip(bounds, specializations[2::2], strict=True):
            check_layout_dispatch(name, body, k, segmented=True)
    if expected:
        raise SystemExit(f"missing pool transactions: {sorted(expected)}")


def writer_id_bits(binary, diagnostic, version64, controlled, pool):
    widths = json.loads(subprocess.check_output([binary, "writer-id-bits"]))
    expected = {}
    if not diagnostic or controlled or pool:
        expected = {"dctl-bounded": 32, "dcotl-bounded": 32}
        if version64:
            wide = widths.get("dctl-bounded-64")
            if wide not in (32, 64):
                raise SystemExit("missing or invalid wide writer ID width")
            expected.update({"dctl-bounded-64": wide, "dcotl-bounded-64": wide})
    if widths != expected or any(type(bits) is not int for bits in widths.values()):
        raise SystemExit("unexpected writer ID widths")
    return widths


def check_evidence(out, diagnostic, version64=False, controlled=False, pool=False, codegen=False):
    binary = check_artifact(json.loads((out / "artifact.json").read_text()), diagnostic, version64, controlled, pool, codegen)
    files = inventory(out)
    if sha256(binary) != files["stm-bench"] or sha256(binary.with_suffix(".map")) != files["link.map"]:
        raise SystemExit("binary or link map changed")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"]).strip()
    elf = (out / "stm-bench").read_bytes()
    if not elf.startswith(b"\x7fELF") or b"revision=" + revision + b"\n" not in elf:
        raise SystemExit("expected a release ELF built at the current Git revision")
    tree = runtime_text(out, "tree.txt")
    required = {"stm-bench", "stm", "stm-backends", "stm-spi", "stm-workloads"}
    if pool:
        required.update(POOL_CRATES)
    if required - set(re.findall(r"^(\S+) v\d", tree, re.M)):
        raise SystemExit("incomplete runtime dependency tree")
    shared, _, padded = (out / "expanded.rs").read_text().partition(PADDED_MARKER)
    if pool:
        check_pool(shared)
    elif controlled:
        check_batch(shared)
    else:
        check_expansion(shared, TRANSACTIONS)
        padded, _, bodies = padded.partition(CODEGEN_MARKER)
        check_expansion(padded, PADDED)
        if codegen:
            check_expansion(bodies, ("transfer", "bit_flip", "sum8", *PADDED), paired=True)
    check_paths(out, diagnostic, version64, controlled, pool, codegen)
    return files, writer_id_bits(binary, diagnostic, version64, controlled, pool)


def collect(out, diagnostic=False, version64=False, controlled=False, pool=False, codegen=False):
    enabled = cargo_features(diagnostic, version64, controlled, pool, codegen)
    out.mkdir(parents=True)
    features = ["--features", ",".join(enabled)] if enabled else []
    target_dir = ["--target-dir", str(target_root(diagnostic, version64, controlled, pool, codegen))] if enabled else []
    artifact = build(diagnostic, version64, features, target_dir, controlled, pool, codegen)
    source = check_artifact(artifact, diagnostic, version64, controlled, pool, codegen)
    (out / "artifact.json").write_text(json.dumps(artifact, indent=2))
    binary = out / "stm-bench"
    shutil.copy2(source, binary)
    shutil.copyfile(source.with_suffix(".map"), out / "link.map")
    batch = ["--features", "explicit-layout", "explicit::batch_transactions::batch"] if controlled else []
    if pool:
        batch = ["--features", "explicit-layout,free-list,indexed,bitmap,worker-free-list,hierarchical-bitmap",
                 "explicit::pool_eval_transactions::pool_eval"]
    for name, cmd in [
        ("tree.txt", ["cargo", "+stable", "tree", "--locked", "-p", "stm-bench",
                      "--edges", "normal,no-proc-macro", "--prefix", "none", *features]),
        ("expanded.rs", ["cargo", "+stable", "expand", "--locked", "--release",
                         "-p", "stm-workloads", *target_dir, *batch]),
        ("disassembly.txt", ["objdump", "-Cd", binary]),
        ("symbols.txt", ["nm", "-CS", "--size-sort", binary]),
    ]:
        with (out / name).open("wb") as f:
            subprocess.run(cmd, check=True, stdout=f)
            if name == "expanded.rs" and not controlled and not pool:
                # Preserve a separate expansion of the 1,024-cell variants.
                f.write(PADDED_MARKER.encode())
                f.flush()
                subprocess.run(["cargo", "+stable", "expand", "--locked", "--release",
                                "-p", "stm-workloads", *target_dir,
                                "shared::measured"], check=True, stdout=f)
                if codegen:
                    f.write(CODEGEN_MARKER.encode())
                    f.flush()
                    subprocess.run(["cargo", "+stable", "expand", "--locked", "--release",
                                    "-p", "stm-bench", "--bin", "stm-bench", *target_dir, *features,
                                    "codegen::bodies"], check=True, stdout=f)
    files, widths = check_evidence(out, diagnostic, version64, controlled, pool, codegen)
    (out / "hashes.json").write_text(json.dumps(files, indent=2))
    print("Review the evidence before approval.", files["stm-bench"], "writer_id_bits", widths)


def approve(out, review, diagnostic=False, version64=False, controlled=False, pool=False, codegen=False):
    files, widths = check_evidence(out, diagnostic, version64, controlled, pool, codegen)
    if files != json.loads((out / "hashes.json").read_text()):
        raise SystemExit("evidence changed")
    digest = files["stm-bench"]
    if any(review.samefile(out / name) for name in [*EVIDENCE, "hashes.json"]):
        raise SystemExit("review notes must be separate from collected evidence")
    notes = review.read_text().strip()
    if not re.search(rf"(?<![0-9a-f]){digest}(?![0-9a-f])", notes, re.I) or notes.lower() == digest:
        raise SystemExit("review notes and the reviewed ELF SHA-256 are required")
    result = dict(result="pass", binary_sha256=digest, evidence=str(out.resolve()),
                  hashes=files, review=notes, writer_id_bits=widths)
    path = executable(diagnostic, version64, controlled, pool, codegen).with_name(f"stm-bench.{digest}.g05.json")
    with (out / "g05.json").open("x") as f:
        json.dump(result, f, indent=2)
    # Publish a complete receipt next to this build, even for a repeated audit.
    with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
        pending = Path(tmp) / path.name
        shutil.copyfile(out / "g05.json", pending)
        pending.replace(path)
    print(path)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)
    for action in [collect, approve]:
        command = commands.add_parser(action.__name__, allow_abbrev=False)
        command.set_defaults(action=action)
        command.add_argument("out", type=Path)
        command.add_argument("--diagnostic", action="store_true", help="use the separate diagnostic build")
        variant = command.add_mutually_exclusive_group()
        variant.add_argument("--codegen", action="store_true", help="audit the paired RQ1 bodies")
        variant.add_argument("--pool", action="store_true", help="audit the I20 pool engines")
        variant.add_argument("--controlled", action="store_true", help="audit the I19 STM and Mutex engines")
        variant.add_argument("--version64", action="store_true", help="audit both version widths in a separate build")
        if action == approve:
            command.add_argument("review", type=Path)
    options = vars(parser.parse_args(argv))
    try:
        options.pop("action")(**options)
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"G05: {error}") from error


if __name__ == "__main__":
    main()
