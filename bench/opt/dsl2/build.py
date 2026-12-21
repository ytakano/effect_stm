"""Build the array probe from a selected workspace, keeping its sources intact."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workspace", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True)
    source = Path(__file__).resolve().with_name("probe.rs")
    probe = out / "probe"
    artifacts = subprocess.check_output([
        "cargo", "+stable", "build", "--locked", "--release",
        "-p", "stm-backends", "-p", "stm-workloads", "--features",
        "stm-backends/all-backends,stm-backends/version64",
        "--message-format=json-render-diagnostics",
    ], cwd=args.workspace, text=True)
    cmd = ["rustc", "+stable", "--edition=2024", "-O", "-Dwarnings",
           "-Crelocation-model=static", source, "-o", probe]
    for artifact in map(json.loads, artifacts.splitlines()):
        if artifact["reason"] != "compiler-artifact":
            continue
        name = artifact["target"]["name"]
        if name in ("stm", "stm_backends", "stm_workloads"):
            lib = Path(artifact["filenames"][0])
            cmd.extend(["--extern", f"{name}={lib}", "-L", f"dependency={lib.parent}"])
    subprocess.run(cmd, check=True)
    (out / "backends.txt").write_bytes(subprocess.check_output([probe]))
    (out / "metadata.txt").write_text(
        subprocess.check_output(["rustc", "+stable", "-Vv"], text=True)
        + "".join(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path}\n"
                  for path in (source, source.with_name("watermark.gdb"), probe))
    )


if __name__ == "__main__":
    main()
