#!/usr/bin/env python3
"""Use the same rustc inputs for each LLD layout of the research programs."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys


def digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main(args):
    if "-o" not in args:
        os.execvp("cc", ["cc", *args])
    output = args.index("-o") + 1
    original = Path(args[output])
    name = {"ss_search": "ss_search", "stm_bench": "stm-bench",
            "read_series": "read_series", "read_graph": "read_graph"}.get(original.name.split("-")[0])
    if not name:
        os.execvp("cc", ["cc", *args])
    root = Path(__file__).resolve().parent
    maps = [i for i, x in enumerate(args) if x.startswith("-Wl,-Map=")]
    if len(maps) != int(name == "stm-bench") or "-fuse-ld=lld" not in args:
        raise SystemExit("expected LLD with the usual STAMP link map")
    objects = [s for s in args if s.endswith((".o", ".rlib", ".a")) and Path(s).is_file()]
    if not any(s.endswith(".o") for s in objects):
        raise SystemExit("expected object files")
    inputs = list(map(digest, objects))
    outputs = {}
    for seed in (17, 43, None):
        layout = "normal" if seed is None else f"layout{seed}"
        dest = root/layout/"bin"/"ordered"/name
        dest.parent.mkdir(parents=True, exist_ok=True)
        if seed is None:
            subprocess.run(["cc", *args], check=True)
            shutil.copy2(original, dest)
            if maps:
                shutil.copy2(args[maps[0]].split("=", 1)[1], dest.with_suffix(".map"))
        else:
            cmd = args.copy()
            cmd[output] = str(dest)
            if maps:
                cmd[maps[0]] = f"-Wl,-Map={dest.with_suffix('.map')}"
            subprocess.run(["cc", *cmd, f"-Wl,--shuffle-sections=.text.*={seed}"], check=True)
        outputs[layout] = digest(dest)
    if inputs != list(map(digest, objects)) or len(set(outputs.values())) != len(outputs):
        raise SystemExit("inputs changed or no change in layout")
    (root/f"{name}.json").write_text(json.dumps(dict(inputs=inputs, outputs=outputs), indent=2)+"\n")


if __name__ == "__main__":
    main(sys.argv[1:])
