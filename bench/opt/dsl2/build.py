"""Build the array probe from a selected workspace, keeping its sources intact."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tomllib


def build(workspace, source, probe):
    manifest = tomllib.loads((workspace / "crates/stm-workloads/Cargo.toml").read_text())
    explicit = "explicit-layout" in manifest.get("features", {})
    backend = tomllib.loads((workspace / "crates/stm-backends/Cargo.toml").read_text())
    package = backend["package"]["name"]
    features = [f"{package}/all-backends", f"{package}/version64"]
    dual = "version32" in backend["features"]
    if dual:
        features.append(f"{package}/version32")
    if explicit:
        features.append("stm-workloads/explicit-layout")
    artifacts = subprocess.check_output([
        "cargo", "+stable", "build", "--locked", "--release",
        "-p", package, "-p", "stm-workloads", "--features",
        ",".join(features),
        "--message-format=json-render-diagnostics",
    ], cwd=workspace, text=True)
    cmd = ["rustc", "+stable", "--edition=2024", "-O", "-Dwarnings",
           "-Crelocation-model=static", source, "-o", probe]
    if dual:
        cmd.extend(["--cfg", "version32"])
    if explicit:
        cmd.extend(["--cfg", "explicit_layout"])
    # The original OPT8 trees predate I27's typed fixed regions.
    layout = workspace / "crates/stm-compiler/src/generate/layout.rs"
    if explicit or (layout.is_file() and "pub fn with_layout" in layout.read_text()):
        cmd.extend(["--cfg", "typed_layout"])
    for artifact in map(json.loads, artifacts.splitlines()):
        if artifact["reason"] != "compiler-artifact":
            continue
        name = artifact["target"]["name"]
        if name in ("stm", "stm_backends", "stm_workloads"):
            lib = Path(artifact["filenames"][0])
            cmd.extend(["--extern", f"{name}={lib}", "-L", f"dependency={lib.parent}"])
    subprocess.run(cmd, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workspace", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True)
    source = Path(__file__).resolve().with_name("probe.rs")
    probe = out / "probe"
    build(args.workspace, source, probe)
    (out / "backends.txt").write_bytes(subprocess.check_output([probe]))
    (out / "metadata.txt").write_text(
        subprocess.check_output(["rustc", "+stable", "-Vv"], text=True)
        + "".join(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path}\n"
                  for path in (source, source.with_name("watermark.gdb"), probe))
    )


if __name__ == "__main__":
    main()
