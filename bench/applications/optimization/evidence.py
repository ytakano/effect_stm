"""Package a complete measurement directory locally without extracting archived code."""
import argparse
import gzip
import hashlib
from pathlib import Path
import tarfile

from ..records import decode, file_hash, require, unseal
from . import build, document, prefix


def sources():
    """Capture the host-side collection and reporting code separately from the Rust build."""
    bench = Path("bench")
    files = {Path("README.md"), Path("plan/ss_stm.md"), Path("docs/local_search_evaluation.html"),
             Path("crates/stm-conformance/tests/ss_shared_groups.rs"),
             bench/"hx90.py", bench/"hx90_snapshot.py", bench/"evaluation/recording.c",
             Path("docs/local_search_optimization.html"), *(build.HERE/"data").glob("*.csv"),
             build.HERE/"data/summary.json",
             Path("plan/local_search_optimization.md"), build.HERE/"watermark.gdb",
             *(build.HERE/"locks").glob("Cargo.*"), build.HERE/"locks/src/main.rs"}
    for directory in (bench/"stamp", bench/"applications", bench/"applications/local", build.HERE):
        files.update(p for p in directory.iterdir() if p.suffix in (".py", ".css", ".js", ".md"))
    return sorted(files)


def stream(path, members):
    with path.open("xb") as fp, gzip.GzipFile(filename="", mode="wb", fileobj=fp,
                                              compresslevel=1, mtime=0) as packed:
        with tarfile.open(mode="w|", fileobj=packed, dereference=True) as writer:
            for file in members:
                require(file.is_file() and not file.is_symlink(), f"not a regular file: {file}")
                item = writer.gettarinfo(str(file))
                item.uid = item.gid = item.mtime = 0
                item.uname = item.gname = ""
                with file.open("rb") as data:
                    writer.addfile(item, data)


def inspect(path, hashes):
    found = set()
    with tarfile.open(path, "r|gz") as reader:
        for item in reader:
            require(item.isfile() and item.name in hashes and item.name not in found,
                    f"unexpected archive member {item.name}")
            digest = hashlib.sha256()
            with reader.extractfile(item) as fp:
                while chunk := fp.read(1 << 20):
                    digest.update(chunk)
            require(digest.hexdigest() == hashes[item.name], f"archive mismatch: {item.name}")
            found.add(item.name)
    require(found == hashes.keys(), "incomplete evidence")


def package(root, verify):
    require(root.parent == Path("results") and not root.is_symlink() and root.name not in ("", ".."),
            "expected results/<run-id>")
    archive = root.with_name(root.name+"-evidence.tar.gz")
    listing = root.with_name(root.name+"-SHA256SUMS")
    source = root/"scripts.tar.gz"
    data = document.read(build.HERE/"data")
    require({r["run"] for r in data["artifacts"]} == {root.name}, "report belongs to another run")
    pairs = document.validate(data)
    digest = prefix.check(root)
    require({r["initial_aa"] for r in data["artifacts"]} == {digest}, "wrong A/A sample")
    for case in ("aa", "reread", "index"):
        receipt = unseal(decode((root/f"short/{case}/complete-{pairs}.json").read_bytes()))
        require(receipt["pairs"] == pairs and (root/f"stamp/{case}/completion-{pairs}.gz").is_file(),
                f"missing completion record {case}")
    require((root/"stamp/quiet/completion-12.gz").is_file(), "missing supplemental A/A")
    if not verify:
        require(not archive.exists() and not listing.exists(), "archive already exists")
        if not source.exists():
            stream(source, sources())
    inspect(source, {str(p): file_hash(p) for p in sources()})
    files = []
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink() and path.suffix != ".pending" and not path.name.startswith("fatal-"),
                f"unexpected or unfinished file: {path}")
        if path.is_file():
            files.append(path)
    checksums = {str(p): file_hash(p) for p in files}
    if not verify:
        stream(archive, files)
    inspect(archive, checksums)
    checksums[str(archive)] = file_hash(archive)
    lines = "".join(f"{value}  {key}\n" for key, value in checksums.items())
    if not verify:
        with listing.open("x") as fp:
            fp.write(lines)
    require(listing.read_text() == lines, "changed evidence listing")
    print(archive, len(files), "files", archive.stat().st_size, "bytes", checksums[str(archive)])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    package(args.root, args.verify)


if __name__ == "__main__":
    main()
