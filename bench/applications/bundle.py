"""Collect local evidence, with reproducible tar metadata and byte-for-byte checks."""
import argparse
import hashlib
from pathlib import Path
import tarfile

from .campaign import STAGES, directory
from .overview import DISTRIBUTION
from .records import file_hash, require
from .runner import ROOT


def evidence(prefix, audit):
    folders = [DISTRIBUTION, audit, ROOT/"audit-flow", directory(prefix,"flow"),
               directory(prefix,"issue41")]
    for stage, targets in STAGES.items():
        base = directory(prefix, stage)
        for target in targets:
            require((base/target/"checks/final.json").is_file(), f"unfinished {base/target}")
        folders.append(base)
    for stage, target in (("issue41","line"),("flow","verify"),("flow","pilot"),("flow","full")):
        require((directory(prefix,stage)/target/"checks/final.json").is_file(), "missing follow-up")
    paths = [ROOT/(prefix+"-frequency.json"), ROOT/(prefix+"-cppc.json"),
             ROOT/(prefix+"-progress.md"), ROOT/"validation/clock-overhead.json"]
    paths.extend(directory(prefix, "summary").glob("*.csv"))
    for folder in folders:
        require(folder.is_dir(), f"missing {folder}")
        paths.extend(p for p in folder.rglob("*") if p.is_file())
    checks = ROOT/"validation"
    for p in checks.iterdir():
        if p.is_file() and p.suffix in (".log",".json",".txt",".sh"):
            paths.append(p)
    require(all(p.is_file() and p.is_relative_to(ROOT) and ".." not in p.parts and not p.is_symlink()
                and p.resolve().is_relative_to(ROOT.resolve()) for p in paths),
            "missing or linked evidence")
    return sorted(set(paths))


def inspect(archive, hashes):
    seen = set()
    with tarfile.open(archive,"r|xz") as reader:
        for item in reader:
            require(item.isfile() and item.name in hashes and item.name not in seen,
                    f"unexpected member {item.name}")
            seen.add(item.name)
            digest = hashlib.sha256()
            with reader.extractfile(item) as fp:
                while chunk := fp.read(1<<20):
                    digest.update(chunk)
            require(digest.hexdigest() == hashes[item.name], f"archive mismatch {item.name}")
    require(len(seen) == len(hashes), "incomplete archive")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prefix", default="hx90-app-02")
    parser.add_argument("--audit", type=Path, default=ROOT/"audit-02")
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    archive = ROOT/(args.prefix+"-evidence.tar.xz")
    checksum = directory(args.prefix, "summary")/"SHA256SUMS"
    if args.verify:
        hashes = {}
        for row in checksum.read_text().splitlines():
            sha, path = row.split("  ", 1)
            p = Path(path)
            require(p.is_relative_to(ROOT) and ".." not in p.parts and path not in hashes and
                    not p.is_symlink() and p.resolve().is_relative_to(ROOT.resolve()) and
                    file_hash(p)==sha, f"evidence mismatch {path}")
            hashes[path] = sha
        hashes.pop(str(archive))
    else:
        paths = evidence(args.prefix,args.audit)
        hashes = {str(p):file_hash(p) for p in paths}
        require(not checksum.exists(), "existing checksums")
        with tarfile.open(archive,"x:xz",preset=3,dereference=True) as tar:
            for p in paths:
                item = tar.gettarinfo(str(p))
                item.uid = item.gid = item.mtime = 0
                item.uname = item.gname = ""
                item.mode = 0o644
                with p.open("rb") as fp:
                    tar.addfile(item,fp)
        with checksum.open("x") as fp:
            for name, sha in hashes.items():
                print(sha+"  "+name,file=fp)
            print(file_hash(archive)+"  "+str(archive),file=fp)
    inspect(archive,hashes)
    print(archive,archive.stat().st_size,"bytes",len(hashes),"files",file_hash(archive))


if __name__ == "__main__":
    main()
