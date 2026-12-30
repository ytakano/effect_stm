"""Fetch only the pinned upstream STAMP release. Validate uncompressed inputs."""
import gzip
import hashlib
from pathlib import Path
import tarfile
import urllib.request

REVISION = "9222e2707e598448d90112991a3a90544469d4b4"
ROOT = Path("target/paper-stamp")
ARCHIVE = Path("target/paper-stamp.tar.gz")
SHA256 = "544b4ac54a14de6bd6be18e7ebfa06f13b47d89a7ee36c39563f611ef7f9df8a"
FILES = {
    "yada/inputs/ttimeu10000.2.poly": "6b52990713cf0ea58e499b59adc0734a06b2061b47ae10a86ff7e80650c8de33",
    "yada/inputs/ttimeu10000.2.node": "65b56821810591b8875a636ad7e400888e8b3df1e3f1d40d2c07d22d0d3d2acf",
    "yada/inputs/ttimeu10000.2.ele": "dbd423fbd164c2137f0d14fd2bf9a02541add5562183e80eeedcae0c07111e15",
    "kmeans/inputs/random-n65536-d32-c16.txt": "977b0132992122a1bc61abeac649b58a210cfe1dcc32be744b3cd0b168b0a302",
    "labyrinth/inputs/random-x512-y512-z7-n512.txt": "95b975b90ff7790bcfa46c38c6cd0bf5380407451a385016837ffbf842f1c3e7",
    "yada/inputs/ttimeu1000000.2.ele": "3e8befca496fb3b59ff7c858c4ca88cb769fdb102579a69008c405b5d0911292",
    "yada/inputs/ttimeu1000000.2.node": "5258436e17b9618c9455f11ab5358ad326d16eafa3b3decb956d5ce62cd3aa0d",
    "yada/inputs/ttimeu1000000.2.poly": "729e4895e408bac10ec1d8cf5447923bd40ae08652e24136982f2a9340411e9c",
}


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify():
    for name, expected in FILES.items():
        if digest(ROOT / name) != expected:
            raise ValueError(f"STAMP input mismatch: {name}")


def prepare():
    ROOT.mkdir(parents=True, exist_ok=True)
    if not ARCHIVE.exists():
        url = f"https://codeload.github.com/kozyraki/stamp/tar.gz/{REVISION}"
        with urllib.request.urlopen(url, timeout=120) as response:
            tmp = ARCHIVE.with_suffix(".part")
            tmp.write_bytes(response.read())
        if digest(tmp) != SHA256:
            raise ValueError("unrecognized archive")
        tmp.replace(ARCHIVE)
    if digest(ARCHIVE) != SHA256:
        raise ValueError("unrecognized archive")
    with tarfile.open(ARCHIVE) as tar:
        for name in FILES:
            out = ROOT / name
            if out.exists():
                continue
            compressed = not name.startswith("labyrinth/")
            src = f"stamp-{REVISION}/{name}" + (".gz" if compressed else "")
            with tar.extractfile(src) as stream:
                data = stream.read()
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_bytes(gzip.decompress(data) if compressed else data)
    verify()


if __name__ == "__main__":
    prepare()
