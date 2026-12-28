"""Link the bounded workload to the separately verified contiguous release."""
from pathlib import Path
import subprocess

from bench.applications.records import file_hash, require, seal
from bench.applications.reread import build as releases
from bench.applications.runner import save

if __package__:
    from . import bounded, challenge, prepare
else:
    import bounded, challenge, prepare


def build(root, variant):
    # The frozen bounded builder verifies the earlier patch set. Only the
    # source check differs here. Keep its generated Rust and binding format.
    prepare.verify(Path.cwd(), "contiguous")
    current = bounded.identity(root, variant)
    require(releases.shared.freeze(root) == current["source"], "release source mismatch")
    exe = bounded.executable(root, variant)
    meta = exe.with_suffix(".json")
    if meta.exists():
        bounded.driver(bounded.POLICY).binding(root, (variant,))
        return
    exe.parent.mkdir(parents=True, exist_ok=True)
    source = exe.with_suffix(".rs")
    with source.open("x") as out:
        out.write(challenge.render())
    deps = Path("target")/root.name/variant/"release/deps"
    libs, hashes = [], {}
    for name in ("stm", "stm_backends"):
        [lib] = deps.glob(f"lib{name}-*.rlib")
        hashes[str(lib)] = file_hash(lib)
        libs.extend(["--extern", f"{name}={lib}"])
    cmd = ["rustc", "+stable", "--edition", "2024", "--crate-name", "challenge", "-D", "warnings",
           "-C", "panic=abort", "-O", "-L", f"dependency={deps}", *libs, str(source), "-o", str(exe)]
    require(not exe.exists(), "unregistered challenge executable")
    subprocess.run(cmd, check=True, timeout=180)
    require(current == bounded.identity(root, variant) and source.read_text() == challenge.render()
            and all(file_hash(k) == v for k, v in hashes.items()), "changed driver inputs")
    save(meta, seal(dict(**current, command=cmd, libraries=hashes, generated=file_hash(source),
                         executable=file_hash(exe))))
