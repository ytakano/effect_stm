"""Collect release evidence. Approve only after reviewing the saved files."""
import argparse
import hashlib
import json
import re
import shutil
import subprocess
from pathlib import Path

EXE = Path("target/release/stm-bench")
EVIDENCE = ["artifact.json", "stm-bench", "link.map", "tree.txt", "expanded.rs", "disassembly.txt", "symbols.txt"]


def sha256(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def inventory(out):
    return {name: sha256(out / name) for name in EVIDENCE}


def collect(out):
    out.mkdir(parents=True)
    build = subprocess.run(
        ["cargo", "+stable", "build", "--locked", "--release", "-p", "stm-bench",
         "--message-format=json-render-diagnostics"],
        stdout=subprocess.PIPE, check=True, text=True,
    )
    artifacts = [
        message for message in map(json.loads, build.stdout.splitlines())
        if message["reason"] == "compiler-artifact"
        and message["target"]["name"] == "stm-bench"
        and message["target"]["kind"] == ["bin"]
        and not message["profile"]["test"]
    ]
    if len(artifacts) != 1 or artifacts[0]["executable"] != str(EXE.absolute()):
        raise SystemExit("unexpected Cargo executable; use the default target directory and host target")
    artifact = artifacts[0]
    executable = Path(artifact["executable"])
    (out / "artifact.json").write_text(json.dumps(artifact, indent=2))
    binary = out / "stm-bench"
    shutil.copy2(executable, binary)
    shutil.copyfile(executable.with_suffix(".map"), out / "link.map")
    for name, cmd in [
        ("tree.txt", ["cargo", "+stable", "tree", "--locked", "-p", "stm-bench",
                      "--edges", "normal,no-proc-macro", "--prefix", "none"]),
        ("expanded.rs", ["cargo", "+stable", "expand", "--locked", "--release", "-p", "stm-workloads"]),
        ("disassembly.txt", ["objdump", "-Cd", binary]),
        ("symbols.txt", ["nm", "-CS", "--size-sort", binary]),
    ]:
        with (out / name).open("wb") as f:
            subprocess.run(cmd, check=True, stdout=f)
    for name in EVIDENCE[2:]:
        text = (out / name).read_text()
        if not text.strip():
            raise SystemExit(f"empty {name}")
        if name != "expanded.rs" and re.search(r"stm[-_](reference|ir|macros|compiler)\b", text):
            raise SystemExit(f"unexpected dependency or symbol in {name}")
    # Match each monomorphization by address and size in the ELF and LLD map.
    symbols = (out / "symbols.txt").read_text()
    link_map = (out / "link.map").read_text()
    pattern = r"(stm_bench::measure::execute::<[^\n]+>)$"
    nm = re.findall(r"^([0-9a-f]+) ([0-9a-f]+) [tT] " + pattern, symbols, re.M)
    lld = re.findall(r"^ *([0-9a-f]+) +[0-9a-f]+ +([0-9a-f]+) +[0-9]+ +" + pattern, link_map, re.M)

    def entries(rows):
        return {(int(addr, 16), int(size, 16), name) for addr, size, name in rows}

    if not nm or entries(nm) != entries(lld):
        raise SystemExit("missing or stale LLD map (check stm-bench link flags)")
    (out / "hashes.json").write_text(json.dumps(inventory(out), indent=2))
    print("Review the evidence before approval.", sha256(binary))


def approve(out, review):
    files = inventory(out)
    digest = sha256(EXE)
    if files != json.loads((out / "hashes.json").read_text()) or digest != files["stm-bench"]:
        raise SystemExit("evidence or binary changed")
    notes = review.read_text().strip()
    if not notes:
        raise SystemExit("review notes required")
    result = dict(result="pass", binary_sha256=digest, evidence=str(out.resolve()),
                  hashes=files, review=notes)
    path = EXE.with_name(f"stm-bench.{digest}.g05.json")
    path.write_text(json.dumps(result, indent=2))
    shutil.copyfile(path, out / "g05.json")
    print(path)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)
    for action in [collect, approve]:
        command = commands.add_parser(action.__name__)
        command.set_defaults(action=action)
        command.add_argument("out", type=Path)
        if action == approve:
            command.add_argument("review", type=Path)
    options = vars(parser.parse_args())
    options.pop("action")(**options)
