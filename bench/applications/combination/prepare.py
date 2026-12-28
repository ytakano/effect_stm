"""Reconstruct the reviewed copy from the pinned Git tree, keeping defaults untouched."""
from pathlib import Path
import subprocess
import sys
import tempfile

REV = "bd2575055cd80296212a2f55c2787bf7563ef5cb"
HERE = Path(__file__).resolve().parent
PATCH = HERE/"experiment.patch"


def materialize(directory):
    directory.mkdir(parents=True)
    with tempfile.TemporaryFile() as archive:
        subprocess.run(["git", "archive", "--format=tar", REV], cwd=HERE.parents[2], stdout=archive, check=True)
        archive.seek(0)
        subprocess.run(["tar", "-xf", "-"], cwd=directory, stdin=archive, check=True)
    subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"],
                   cwd=directory, input=PATCH.read_bytes(), check=True)


def verify():
    """Check all release inputs, generators, test scripts and measurement programs."""
    from bench.applications.optimization.build import sources
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)/"source"
        materialize(root)
        files = {Path(name) for name in sources()}
        for pattern in ("bench/**/*.py", "bench/**/*.rs", "crates/**/*.rs"):
            files.update(f.relative_to(root) for f in root.glob(pattern))
            files.update(Path().glob(pattern))
        for relative in sorted(files):
            if (root/relative).read_bytes() != relative.read_bytes():
                raise ValueError(f"experiment patch differs at {relative}")


if __name__ == "__main__":
    materialize(Path(sys.argv[1]))
