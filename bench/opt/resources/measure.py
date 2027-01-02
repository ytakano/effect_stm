"""Run from the repository root on x86-64 Linux with GNU binutils and GDB."""
import argparse
import csv
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1]))
import g05


def output(*args):
    return subprocess.check_output(args, text=True)


def build(probe):
    manifest = tomllib.loads(Path("crates/stm-workloads/Cargo.toml").read_text())
    explicit = "explicit-layout" in manifest.get("features", {})
    backend = tomllib.loads(Path("crates/stm-backends/Cargo.toml").read_text())
    package = backend["package"]["name"]
    features = [f"{package}/all-backends", f"{package}/version64"]
    dual = "version32" in backend["features"]
    if dual:
        features.append(f"{package}/version32")
    if explicit:
        features.append("stm-workloads/explicit-layout")
    artifacts = output("cargo", "+stable", "build", "--locked", "--release",
                       "-p", package, "-p", "stm-workloads", "--features",
                       ",".join(features),
                       "--message-format=json-render-diagnostics")
    args = ["rustc", "+stable", "--edition=2024", "-O", "-Dwarnings",
            "-Crelocation-model=static", HERE / "probe.rs", "-o", probe]
    if dual:
        args.extend(["--cfg", "version32"])
    if explicit:
        args.extend(["--cfg", "explicit_layout"])
    for item in map(json.loads, artifacts.splitlines()):
        if item["reason"] != "compiler-artifact":
            continue
        name = item["target"]["name"]
        if name in ("stm", "stm_spi", "stm_backends", "stm_workloads"):
            lib = Path(item["filenames"][0])
            args.extend(["--extern", f"{name}={lib}"])
            args.extend(["-L", f"dependency={lib.parent}"])
    subprocess.run(args, check=True)


def frame(assembly):
    total = 0
    for line in assembly.splitlines():
        match = re.match(r"\s*[0-9a-f]+:\s+(.+)", line)
        if not match:
            continue
        instruction = match[1].strip()
        if re.fullmatch(r"push\s+%r\w+", instruction):
            total += 8
        elif allocation := re.fullmatch(r"sub\s+\$(0x[0-9a-f]+),%rsp", instruction):
            total += int(allocation[1], 16)
        else:
            break
    return total


def symbols(binary, out):
    entries = g05.entries(output("nm", "-CS", binary), r"([0-9a-f]+) +([0-9a-f]+) +[tT] +")
    if entries.keys() != g05.expected_paths(False, True):
        raise ValueError("expected the complete normal dual-width G05 execute set")
    with (out / "symbols.csv").open("w") as file:
        rows = csv.writer(file)
        rows.writerow(["address", "code_bytes", "entry_push_sub_bytes", "symbol"])
        for name, (start, size) in sorted(entries.items()):
            asm = output("objdump", "-d", "--no-show-raw-insn", f"--start-address={start}",
                         f"--stop-address={start + size}", binary)
            rows.writerow([hex(start), size, frame(asm), name])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True)
    symbols(args.binary, out)
    probe = out / "probe"
    build(probe)
    (out / "layout.csv").write_text(output(probe))
    (out / "metadata.txt").write_text(output("rustc", "+stable", "-Vv") + "".join(
        f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path}\n"
        for path in (args.binary, probe)))
    subprocess.run(["gdb", "-nx", "-batch", "-x", HERE / "watermark.gdb", probe],
                   cwd=out, check=True)


if __name__ == "__main__":
    main()
