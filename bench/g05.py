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


def cargo_features(diagnostic, version64):
    return (["diagnostic"] if diagnostic else []) + (["version64"] if version64 else [])


def target_root(diagnostic, version64):
    if version64:
        return Path("target/version64-diagnostic" if diagnostic else "target/version64")
    return Path("target/diagnostic" if diagnostic else "target")


def executable(diagnostic, version64=False):
    target = target_root(diagnostic, version64)
    binary = target / "release/stm-bench"
    for path in (binary, binary.with_suffix(".map")):
        if path.resolve() != path.absolute():
            raise SystemExit(f"unexpected target path alias: {path}")
    return binary


def check_artifact(artifact, diagnostic, version64=False):
    binary = executable(diagnostic, version64)
    if not (
        artifact["reason"] == "compiler-artifact"
        and artifact["target"]["name"] == "stm-bench"
        and artifact["target"]["kind"] == ["bin"]
        and artifact["profile"]["test"] is False
        and artifact["profile"]["opt_level"] == "3"
        and artifact["features"] == cargo_features(diagnostic, version64)
        and artifact["executable"] == str(binary.absolute())
    ):
        raise SystemExit("wrong Cargo artifact; check target, profile, --diagnostic and --version64")
    return binary


def build(diagnostic, version64, features, target_dir):
    for key, value in os.environ.items():
        if value and (key in {"CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_TARGET",
                             "CARGO_BUILD_DIR", "CARGO_BUILD_BUILD_DIR"}
                      or key.startswith("CARGO_PROFILE_RELEASE_")):
            raise SystemExit(f"unset {key} for the standard host release build")
    executable(diagnostic, version64)  # Reject aliases before Cargo can overwrite the other build.
    result = subprocess.run(
        ["cargo", "+stable", "build", "--locked", "--release", "-p", "stm-bench",
         "--message-format=json-render-diagnostics", *features, *target_dir],
        stdout=subprocess.PIPE, check=True, text=True,
    )
    artifacts = []
    backend_seen = False
    for message in map(json.loads, result.stdout.splitlines()):
        if message["reason"] != "compiler-artifact":
            continue
        name = message["target"]["name"]
        if name in {"stm", "stm_macros", "stm_workloads"} and "explicit-layout" in message["features"]:
            raise SystemExit(f"unexpected explicit-layout in {name}")
        if name == "stm_backends":
            enabled = set(message["features"])
            if "test-hooks" in enabled or ("version64" in enabled) != version64:
                raise SystemExit("unexpected stm-backends features")
            backend_seen = True
        if name == "stm-bench" and message["target"]["kind"] == ["bin"]:
            artifacts.append(message)
    if not backend_seen:
        raise SystemExit("missing stm-backends artifact")
    if len(artifacts) != 1:
        raise SystemExit("expected one stm-bench executable")
    return artifacts[0]


def entries(text, columns, *, lld=False):
    # LLD may expose a numeric LLVM suffix that GNU nm and objdump omit.
    # Compare the underlying name, still rejecting duplicates after normalization.
    suffix = r"(?: \(\.llvm\.[0-9]+\))?" if lld else ""
    pattern = re.compile(columns + r"(stm_bench::measure::execute\w*::<.+>)" + suffix)
    found = {}
    for line in text.splitlines():
        if EXECUTE not in line or not re.search(r"\bstm_bench::measure::execute\w*::", line):
            continue
        match = pattern.fullmatch(line)
        if not match:
            raise SystemExit(f"malformed execute symbol: {line}")
        address, size, name = match.groups()
        if name in found or int(size, 16) == 0:
            raise SystemExit(f"duplicate or empty symbol: {name}")
        found[name] = (int(address, 16), int(size, 16))
    return found


def expected_paths(diagnostic, version64=False):
    counts = "stm_backends::diagnostics::Counts" if diagnostic else "()"
    native = f"stm_backends::atomic::Native, {counts}"
    types = [
        "stm_backends::global::GlobalLock",
        f"stm_backends::tl2::Bounded<{native}>",
        f"stm_backends::norec::Bounded<{native}>",
    ]
    if diagnostic:
        types = [f"stm_bench::diagnostic::Measured<{ty}>" for ty in types]
    else:
        types += [
            f"stm_backends::dctl::Bounded<{native}, false>",
            f"stm_backends::dctl::Bounded<{native}, true>",
            f"stm_backends::two_plsf::Bounded<{native}>",
            f"stm_backends::multiverse::Bounded<{native}>",
        ]
    clocks = ("false",) if diagnostic else ("false", "true")
    paths = {f"{EXECUTE}::<{ty}, {clock}>" for ty in types for clock in clocks}
    for workload in ("bit_flip", "ring", "array_sum8", "list8"):
        paths.update(f"{EXECUTE}_{workload}::<{ty}, {clock}>"
                     for ty in types[:3] for clock in clocks)
    if version64:
        # The observer and diagnostic types remain in their original modules.
        paths |= {name.replace("stm_backends::", "stm_backends::wide::", 1)
                  for name in paths if "global::GlobalLock" not in name}
    return paths


def check_paths(out, diagnostic, version64=False):
    nm = entries(runtime_text(out, "symbols.txt"), r"([0-9a-f]+) +([0-9a-f]+) +[tT] +")
    lld = entries(runtime_text(out, "link.map"),
                  r" *([0-9a-f]+) +[0-9a-f]+ +([0-9a-f]+) +[0-9]+ +", lld=True)
    if not nm or nm != lld:
        raise SystemExit("missing or stale LLD map (check stm-bench link flags)")
    # Require the exact backend and clock matrix for each workload family.
    if any(("stm_bench::diagnostic::Measured<" in name) != diagnostic for name in nm):
        raise SystemExit("wrong build in execute symbols")
    unexpected = set(nm) ^ expected_paths(diagnostic, version64)
    if unexpected:
        raise SystemExit(f"unexpected execute coverage: {sorted(unexpected)}")
    # objdump may pick only one label for aliased functions.
    labels = re.findall(r"^([0-9a-f]+) <.+>:$", runtime_text(out, "disassembly.txt"), re.M)
    if {addr for addr, _ in nm.values()} - {int(label, 16) for label in labels}:
        raise SystemExit("missing execute disassembly")


def check_expansion(source, expected):
    # The shared emitter uses const M on run_inner, with R and W preceding
    # it. Check each complete entry body so the forced metered path cannot
    # mask an absent or inverted budget check in the ordinary entry.
    metered = "self.run_inner::<R,W,true>(cx,policy)"
    static = "self.run_inner::<R,W,false>(cx,policy)"
    entries = {
        "run": "{ifpolicy.instruction_budget()>=K{" + static + "}else{" + metered + "}}",
        "run_metered": "{" + metered + "}",
    }
    parts = re.split(r"\bpub mod (\w+)\s*\{", source)
    found = set()
    for name, body in zip(parts[1::2], parts[2::2]):
        if name not in expected:
            continue
        code = re.sub(r"\s+", "", body)
        if not re.search(r"fnrun_inner<[^>]*constM:__p::bool,?>", code):
            raise SystemExit(f"incomplete workload expansion for {name}")
        for entry, required in entries.items():
            signatures = list(re.finditer(f"pubfn{entry}" + r"<[^{};]*(?=\{)", code))
            if len(signatures) != 1 or not code.startswith(required, signatures[0].end()):
                raise SystemExit(f"invalid budget dispatch for {name}::{entry}")
        found.add(name)
    if set(expected) - found:
        raise SystemExit("incomplete workload expansion")


def check_evidence(out, diagnostic, version64=False):
    binary = check_artifact(json.loads((out / "artifact.json").read_text()), diagnostic, version64)
    files = inventory(out)
    if sha256(binary) != files["stm-bench"] or sha256(binary.with_suffix(".map")) != files["link.map"]:
        raise SystemExit("binary or link map changed")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"]).strip()
    elf = (out / "stm-bench").read_bytes()
    if not elf.startswith(b"\x7fELF") or b"revision=" + revision + b"\n" not in elf:
        raise SystemExit("expected a release ELF built at the current Git revision")
    tree = runtime_text(out, "tree.txt")
    required = {"stm-bench", "stm", "stm-backends", "stm-spi", "stm-workloads"}
    if required - set(re.findall(r"^(\S+) v\d", tree, re.M)):
        raise SystemExit("incomplete runtime dependency tree")
    shared, _, padded = (out / "expanded.rs").read_text().partition(PADDED_MARKER)
    check_expansion(shared, TRANSACTIONS)
    check_expansion(padded, PADDED)
    check_paths(out, diagnostic, version64)
    return files


def collect(out, diagnostic=False, version64=False):
    out.mkdir(parents=True)
    enabled = cargo_features(diagnostic, version64)
    features = ["--features", ",".join(enabled)] if enabled else []
    target_dir = ["--target-dir", str(target_root(diagnostic, version64))] if enabled else []
    artifact = build(diagnostic, version64, features, target_dir)
    source = check_artifact(artifact, diagnostic, version64)
    (out / "artifact.json").write_text(json.dumps(artifact, indent=2))
    binary = out / "stm-bench"
    shutil.copy2(source, binary)
    shutil.copyfile(source.with_suffix(".map"), out / "link.map")
    for name, cmd in [
        ("tree.txt", ["cargo", "+stable", "tree", "--locked", "-p", "stm-bench",
                      "--edges", "normal,no-proc-macro", "--prefix", "none", *features]),
        ("expanded.rs", ["cargo", "+stable", "expand", "--locked", "--release",
                         "-p", "stm-workloads", *target_dir]),
        ("disassembly.txt", ["objdump", "-Cd", binary]),
        ("symbols.txt", ["nm", "-CS", "--size-sort", binary]),
    ]:
        with (out / name).open("wb") as f:
            subprocess.run(cmd, check=True, stdout=f)
            if name == "expanded.rs":
                # Preserve a separate expansion of the 1,024-cell variants.
                f.write(PADDED_MARKER.encode())
                f.flush()
                subprocess.run(["cargo", "+stable", "expand", "--locked", "--release",
                                "-p", "stm-workloads", *target_dir,
                                "shared::measured"], check=True, stdout=f)
    files = check_evidence(out, diagnostic, version64)
    (out / "hashes.json").write_text(json.dumps(files, indent=2))
    print("Review the evidence before approval.", files["stm-bench"])


def approve(out, review, diagnostic=False, version64=False):
    files = check_evidence(out, diagnostic, version64)
    if files != json.loads((out / "hashes.json").read_text()):
        raise SystemExit("evidence changed")
    digest = files["stm-bench"]
    if any(review.samefile(out / name) for name in [*EVIDENCE, "hashes.json"]):
        raise SystemExit("review notes must be separate from collected evidence")
    notes = review.read_text().strip()
    if not re.search(rf"(?<![0-9a-f]){digest}(?![0-9a-f])", notes, re.I) or notes.lower() == digest:
        raise SystemExit("review notes and the reviewed ELF SHA-256 are required")
    result = dict(result="pass", binary_sha256=digest, evidence=str(out.resolve()),
                  hashes=files, review=notes)
    path = executable(diagnostic, version64).with_name(f"stm-bench.{digest}.g05.json")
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
        command.add_argument("--version64", action="store_true", help="audit both version widths in a separate build")
        if action == approve:
            command.add_argument("review", type=Path)
    options = vars(parser.parse_args(argv))
    try:
        options.pop("action")(**options)
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"G05: {error}") from error


if __name__ == "__main__":
    main()
