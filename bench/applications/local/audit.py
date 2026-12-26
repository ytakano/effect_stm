"""Tie a successful Cargo audit to precisely the binaries and source files examined."""
import os
from pathlib import Path
import re
import subprocess
import sys

from ..records import BASE, decode, file_hash, require, seal, unseal
from ..runner import capture, save

HERE = BASE/"local"
BUILD = Path("target/application-local/release")
METER = BUILD/"app-measure"
EXE = BUILD/"local-search"
COUNT = Path("target/application-local-counts/release/local-search")
RECEIPT = BUILD.parent/"audit.json"


def hashes(paths):
    return {str(p): file_hash(p) for p in sorted(paths)}


def inputs():
    files = [Path("Cargo.toml"), HERE/"audit.sh", HERE/"audit.py"]
    for name in ("instruments", "local"):
        files.extend([BASE/name/"Cargo.toml", BASE/name/"Cargo.lock"])
        files.extend((BASE/name/"src").rglob("*.rs"))
    for src in Path("crates").glob("*/src"):
        files.append(src.parent/"Cargo.toml")
        files.extend(src.rglob("*.rs"))
    keys = ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER")
    return dict(sha256=hashes(files), rustc=capture("rustc", "+stable", "-Vv"),
                cargo=capture("cargo", "+stable", "-V"),
                flags={k: os.getenv(k) for k in keys})


def verify(receipt):
    proof = unseal(receipt)
    require(inputs() == proof["inputs"], "rebuild: different inputs, compiler or flags")
    require(hashes([EXE, COUNT, METER]) == proof["binaries"], "different executable after audit")
    return proof


def dispatch_frames(text):
    """Keep the x86-64 stack probes of STM constructors out of the direct baseline."""
    frames = {}
    for case, ty in [("radio", "Radio"), ("routing", "Routing")]:
        symbol = f"<<local_search::{case}::{ty} as local_search::model::Problem>::machine>:"
        require(text.count(symbol) == 1, f"missing dispatcher for {case}")
        code = text.split(symbol, 1)[1].split("\n\n", 1)[0]
        # Include probe loops that compute the stack limit with lea. The largest
        # adjustment is a regression check, not a stack high-water measurement.
        amounts = re.findall(r"\bsubq?\s+\$0x([0-9a-f]+),\s*%(?:rsp|r11)\b", code)
        amounts += re.findall(r"\bleaq?\s+-0x([0-9a-f]+)\(%rsp\),\s*%r\w+", code)
        frames[case] = max((int(x, 16) for x in amounts), default=0)
    return frames


def finish(out):
    start = unseal(decode((out/"inputs.json").read_text()))
    evidence, frames = {}, {}
    binaries = hashes([EXE, COUNT, METER])
    for mode in ("normal", "counts"):
        directory = out/mode
        frames[mode] = dispatch_frames((directory/"disassembly.txt").read_text())
        require(max(frames[mode].values()) < 65536, "large stack adjustment before method selection")
        checksums = directory/"evidence.sha256"
        subprocess.run(["sha256sum", "--check", "--quiet", checksums], check=True)
        observed = {}
        for line in checksums.read_text().splitlines():
            value, path = line.split("  ", 1)
            require(path not in observed, "duplicate hash in audit")
            observed[path] = value
        binary = EXE if mode == "normal" else COUNT
        require(all(observed[str(p)] == binaries[str(p)] for p in (binary, METER)),
                "binary changed during audit")
        files = ("tests.log", "tests-dev.log", "features.txt", "tree.txt", "link.map",
                 "symbols.txt", "disassembly.txt", "forbidden.txt", "evidence.sha256")
        evidence[mode] = {name: file_hash(directory/name) for name in files}
    receipt = seal(dict(inputs=start, binaries=binaries, evidence=evidence, dispatch_adjustment=frames))
    verify(receipt)
    save(out/"audit.json", receipt)
    tmp = RECEIPT.with_suffix(".new")
    tmp.write_bytes((out/"audit.json").read_bytes())
    tmp.replace(RECEIPT)


if __name__ == "__main__":
    action, directory = sys.argv[1:]
    if action == "start":
        save(Path(directory)/"inputs.json", seal(inputs()))
    elif action == "finish":
        finish(Path(directory))
    else:
        raise SystemExit("expected start or finish")
