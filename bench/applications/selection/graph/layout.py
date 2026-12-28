"""Repeat the replay protocol with two deterministic linker section shuffles."""

import argparse
import json
from pathlib import Path
import subprocess

if __package__:
    from . import trials
else:
    import trials


SEEDS = (17, 43)


def hashes(folder):
    return {name: trials.digest(folder / name) for name in trials.FEATURES}


def relink(base, folder, seed):
    folder.mkdir(parents=True)
    for name in trials.FEATURES:
        deps = base / f"target-{name}/release/deps"
        cmd = ["rustc", "+stable", "--edition=2024", "-O", "-D", "warnings",
               "-L", f"dependency={deps}", trials.HERE / "replay.rs"]
        for crate in ("stm_spi", "stm_backends"):
            [lib] = deps.glob(f"lib{crate}-*.rlib")
            cmd.extend(["--extern", f"{crate}={lib}"])
        subprocess.run([*cmd, "-C", f"link-arg=-Wl,--shuffle-sections=.text.*={seed}",
                        "-o", folder / name], check=True)


def run(base, root, inputs=None):
    base, root = base.resolve(), root.resolve()
    manifest = base / "build.json"
    binding = trials.digest(manifest)
    original = json.loads(manifest.read_bytes(), object_pairs_hook=trials.unique)
    if (original["sources"] != trials.sources() or original["features"] != trials.FEATURES
            or original["binaries"] != hashes(base)):
        raise ValueError("changed base build")
    if inputs is None:
        if original["rustc"] != subprocess.check_output(["rustc", "+stable", "-vV"], text=True):
            raise ValueError("changed compiler")
        root.mkdir(parents=True)
    seen = set(original["binaries"].values())
    for seed in SEEDS:
        folder = root / str(seed) / "bin"
        if inputs is None:
            relink(base, folder, seed)
        record = dict(original, binaries=hashes(folder), seed=seed, base_build_sha256=binding)
        seen.update(record["binaries"].values())
        path = folder / "build.json"
        if inputs is None:
            path.write_text(json.dumps(record, indent=2) + "\n")
        elif (folder.parent / "replay").exists():
            raise FileExistsError(folder.parent / "replay")
        elif json.loads(path.read_bytes(), object_pairs_hook=trials.unique) != record:
            raise ValueError(f"changed build for seed {seed}")
    if trials.digest(manifest) != binding or trials.sources() != original["sources"]:
        raise ValueError("base build changed during preparation")
    if len(seen) != len(trials.FEATURES) * (1 + len(SEEDS)):
        raise ValueError("duplicate replay binary")
    if inputs is not None:
        for seed in SEEDS:
            folder = root / str(seed)
            trials.measure(folder / "bin", inputs, folder / "replay")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)
    for command in ("build", "measure"):
        sub = commands.add_parser(command)
        sub.add_argument("base", type=Path)
        if command == "measure":
            sub.add_argument("inputs", type=Path)
        sub.add_argument("root", type=Path)
    run(**vars(parser.parse_args()))
