"""Build a clean experiment tree from a pinned commit, or check an existing tree."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
REV = "c4c60d87aaddba22d948ddf0071cff8a09513f67"
STEPS = ("loops", "straight", "guarded", "bounded", "contiguous", "range")
FILES = ("experiment.patch", *(name + ".patch" for name in STEPS[1:]))
PATCHES = {name: FILES[:n] for n, name in enumerate(STEPS, 1)}
PATCHES["contiguous"] += ("vacation.patch",)


def materialize(path, policy):
    path = path.resolve()
    path.mkdir(parents=True)
    with tempfile.TemporaryFile() as archive:
        subprocess.run(["git", "archive", "--format=tar", REV], cwd=HERE.parents[2],
                       stdout=archive, check=True)
        archive.seek(0)
        subprocess.run(["tar", "-xf", "-"], cwd=path, stdin=archive, check=True)
    # Otherwise git can discover the parent checkout and silently skip the patch.
    env = dict(os.environ, GIT_CEILING_DIRECTORIES=str(path.parent))
    for name in PATCHES[policy]:
        subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"],
                       cwd=path, env=env, input=(HERE/name).read_bytes(), check=True)
    if "ss-adaptive" not in (path/"crates/stm-backends/Cargo.toml").read_text():
        raise ValueError("selection patch not applied")


def inputs(tree):
    files = [tree/"Cargo.toml", tree/"Cargo.lock"]
    for folder in ("bench", "crates"):
        files.extend(p for p in (tree/folder).rglob("*") if p.is_file()
                     and "__pycache__" not in p.parts and "target" not in p.relative_to(tree).parts)
    return {p.relative_to(tree) for p in files}


def verify(path, policy):
    with tempfile.TemporaryDirectory() as directory:
        expected = Path(directory)/"reference"
        materialize(expected, policy)
        for file in sorted(inputs(path) | inputs(expected)):
            if (path/file).read_bytes() != (expected/file).read_bytes():
                raise ValueError(f"experiment differs at {file}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("policy", choices=PATCHES)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    (verify if args.verify else materialize)(args.directory, args.policy)
