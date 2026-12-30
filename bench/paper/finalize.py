"""Check the journal and published data before deleting only temporary bins."""
import argparse
import fcntl
from pathlib import Path

from .archive import packed, pending_file, read, save, sha
from .inputs import digest
from .report import check_interrupted_directory, export, reconstruct
from .stats import require


def inventory(root):
    """Bind the seal to every permanent local record, including rejected rounds."""
    paths = [root/"manifest.gz"]
    for folder in ("rounds", "sessions", "end", "failure", "reviews"):
        paths.extend(sorted((root/folder).glob("*.gz")))
    return {str(p.relative_to(root)): digest(p) for p in paths}


def temporary(root):
    """Derive allowed file names from the permanent records, never a user list."""
    refs = set()
    for path in (root/"rounds").glob("*.gz"):
        h = read(path)["row"]["hist"]
        require("bins" not in h and bool(h["n"]) == ("digest" in h), "unexpected histogram")
        if "digest" in h:
            refs.add(h["digest"]+".gz")
    directory = root/"histograms"
    require(not directory.is_symlink(), "linked histogram directory")
    paths = sorted(directory.glob("*.gz"))
    for path in paths:
        require(path.name in refs and not path.is_symlink() and sha(packed(read(path))) == path.stem,
                f"unrecognized or corrupt histogram {path}")
    return paths


def finish(base, stage, published, verify=False, *, feasibility=False, interrupted=False):
    root = base/stage
    if interrupted:
        require(stage == "study" and not feasibility, "only a study can be interrupted")
        require(pending_file(root) is None, "unresolved pending decision")
    seal = root/"seal.gz"
    m = read(root/"manifest.gz")
    require(m.get("format") == 2 and m["stage"] == stage, "wrong journal format or stage")
    if not seal.exists():
        require(not verify, "not yet finalized")
        before = inventory(root)
        tables = reconstruct(base, stage, feasibility=feasibility, interrupted=interrupted)
        files = export(tables, published, check=True)
        paths = temporary(root)
        require(before == inventory(root), "journal changed during verification")
        save(seal, dict(stage=stage, files=files, evidence=before, histograms=len(paths),
                        feasibility=feasibility, interrupted=interrupted))
    # After an interruption, recheck all retained files before resuming removal.
    data = read(seal)
    require(data.get("interrupted", False) is interrupted, "different interruption mode")
    if interrupted:
        check_interrupted_directory(published, data["files"])
    require(data["stage"] == stage and inventory(root) == data["evidence"], "changed evidence")
    for name, expected in data["files"].items():
        require(Path(name).name == name and digest(published/name) == expected,
                f"changed publication {name}")
    paths = temporary(root)
    if verify:
        require(not paths, "cleanup interrupted")
    else:
        for path in paths:
            path.unlink()
    print(f'{stage} {len(data["files"])} tables, {len(data["evidence"])} evidence files, '
          f'{data["histograms"]} checked histograms, {len(paths)} removed')


def main():
    cli = argparse.ArgumentParser(allow_abbrev=False)
    cli.add_argument("stage", choices=("pilot", "smoke", "study", "diagnostic"))
    cli.add_argument("base", type=Path)
    cli.add_argument("published", type=Path)
    retire = cli.add_mutually_exclusive_group()
    retire.add_argument("--feasibility", action="store_true", help="retire an unused pilot")
    retire.add_argument("--interrupted", action="store_true", help="retire a stopped study")
    cli.add_argument("--verify", action="store_true", help="check a finished archive without writes")
    args = cli.parse_args()
    with open("target/paper/measurement.lock", "a") as locked:
        fcntl.flock(locked, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finish(args.base, args.stage, args.published, args.verify, feasibility=args.feasibility,
               interrupted=args.interrupted)


if __name__ == "__main__":
    main()
