"""Require a complete preflight before collecting new screen or filtered measurements."""
import argparse
from pathlib import Path
import re
import subprocess
import sys

from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.runner import save
import screen

DRIVERS = {
    "screen": ("comparison.json", screen.VARIANTS, ("synthetic", "main", "direct", "guard", "confirm")),
    "filtered": ("filtered.json", ("baseline", screen.TRIPLE), ("run",)),
}


def launch(driver, root, stage, names=()):
    manifest, variants, stages = DRIVERS[driver]
    require(stage in ("preflight", *stages), "wrong stage for driver")
    require(not names or stage in ("synthetic", "main", "guard", "confirm"), "unexpected variant arguments")
    root = root.resolve()
    command = [sys.executable, "-B", screen.HERE/(driver+".py"), root, stage, *names]
    receipt = root/"preflight.json"
    expected = [f"{root}/bin/{v}/stm-bench 100 one-round checks passed" for v in variants]

    def evidence(digest):
        return dict(driver=driver, manifest_sha256=digest, log=expected)

    require(not receipt.is_symlink(), "refusing preflight symlink")
    previous = None
    if receipt.exists():
        require(receipt.is_file(), "expected a regular preflight file")
        record = decode(receipt.read_bytes())
        require(isinstance(record, dict), "invalid preflight record")
        previous = unseal(record)
        digest = previous.get("manifest_sha256")
        require(isinstance(digest, str) and re.fullmatch("[0-9a-f]{64}", digest)
                and previous == evidence(digest), "foreign preflight record")

    if stage == "preflight":
        require(not any((root/p).exists() for p in ("micro", "updates", "quick")),
                "cannot certify existing measurements")
        # A failed or interrupted retry must not leave a previous success in force.
        if previous is not None:
            receipt.unlink()
        result = subprocess.run(command, stdout=subprocess.PIPE, text=True)
        print(result.stdout, end="", flush=True)
        result.check_returncode()
        require(result.stdout.splitlines() == expected, "incomplete or foreign preflight log")
        save(receipt, seal(evidence(file_hash(root/manifest))))
        return
    require(previous is not None and previous == evidence(file_hash(root/manifest)),
            "missing or stale preflight")
    subprocess.run(command, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("driver", choices=DRIVERS)
    parser.add_argument("root", type=Path)
    parser.add_argument("stage")
    parser.add_argument("names", nargs="*")
    args = parser.parse_args()
    launch(args.driver, args.root, args.stage, args.names)
