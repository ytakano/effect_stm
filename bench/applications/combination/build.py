"""Build the same isolated tree with all three factors individually switchable."""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import sys

from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.runner import save
from bench.applications.reread import build, quick

HERE = Path(__file__).resolve().parent
COMBOS = ("ordered-prefetch", "compact-ordered-prefetch", "compact-ordered", "compact-prefetch")
CONTROLS = ("position-prefetch", "position", "compact", "ordered", "prefetch")
VARIANTS = ("baseline", *COMBOS, *CONTROLS)


def release(root, variant, cpu, source):
    target = Path("target")/root.name/variant/"release/deps"
    out = root/"bin"/variant
    if not (out/"build.json").exists():
        build.release(root, variant, cpu, source)
    info = unseal(decode((out/"build.json").read_bytes()))
    require(info["source"] == source and info["variant"] == variant
            and info["features"] == build.FEATURES[variant], "wrong build")
    for name, sha in info["artifacts"].items():
        require(file_hash(out/name) == sha, "changed build artifact")
    # A separate driver keeps generated write tests out of both measured programs.
    exe = root/"writes"/variant
    libs = []
    for name in ("stm", "stm_backends"):
        [path] = target.glob(f"lib{name}-*.rlib")
        libs.extend(["--extern", f"{name}={path}"])
    probe = HERE/"writes.rs"
    command = ["rustc", "+stable", "--edition", "2024", "-D", "warnings", "-C", "panic=abort", "-O",
               "-L", f"dependency={target}", *libs, str(probe), "-o", str(exe)]
    marker = exe.with_suffix(".json")
    if not marker.exists():
        subprocess.run(["taskset", "-c", cpu, *command], check=True)
        save(marker, seal(dict(source=source, variant=variant, probe=file_hash(probe),
                               executable=file_hash(exe), command=command, release=file_hash(out/"build.json"))))
    binding = unseal(decode(marker.read_bytes()))
    require(binding["variant"] == variant and binding["source"] == source and
            binding["executable"] == file_hash(exe) and binding["probe"] == file_hash(probe) and
            binding["release"] == file_hash(out/"build.json"), "changed write probe")


def main(root):
    root.mkdir(parents=True, exist_ok=True)
    (root/"writes").mkdir(exist_ok=True)
    source = build.shared.freeze(root)
    # A queue per CPU avoids concurrent compilers on the same isolated core.
    def worker(index):
        for variant in VARIANTS[index::7]:
            release(root, variant, str(2*index+2), source)
    with ThreadPoolExecutor(max_workers=7) as workers:
        list(workers.map(worker, range(7)))
    require(build.shared.freeze(root) == source, "release inputs changed")
    for name in (*COMBOS, *CONTROLS):
        quick.binaries(dict(left=root/"bin/baseline/stm-bench", right=root/"bin"/name/"stm-bench"), name, True)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
