"""Run one checked growable experiment on the dedicated HX90 boot."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

from growable_report import SEEDS, load, require, schedule, validate


BINARY = Path("target/release/examples/growable_groups")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check():
    result = subprocess.run([sys.executable, "-B", "bench/hx90.py", "check",
                             "--expect-clocksource", "hpet"], capture_output=True, text=True)
    require(result.returncode == 0, result.stdout[-1800:] + result.stderr[-600:])
    return json.loads(result.stdout)


def binding():
    require(not subprocess.check_output(["git", "diff", "HEAD", "--name-only"]),
            "commit the measurement sources first")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    return dict(revision=revision, binary=digest(BINARY))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    root = args.directory
    root.mkdir(exist_ok=True, parents=True)
    os.sched_setaffinity(0, {0})
    chosen = binding()
    receipt = root / "binding.json"
    if receipt.exists():
        require(json.loads(receipt.read_text()) == chosen, "commit or executable changed")
    else:
        require(not any(root.iterdir()), "output directory contains unrelated files")
        receipt.write_text(json.dumps(chosen))
    print(chosen, flush=True)
    files = []
    for seed in SEEDS:
        dest = root / f"seed-{seed}.jsonl"
        record = root / f"seed-{seed}.json"
        if record.is_file():
            require(json.loads(record.read_text())["sha256"] == digest(dest), "seed file changed")
        else:
            require(binding() == chosen, "commit or executable changed")
            preflight = check()
            path = root / f"attempt-{seed}-{time.time_ns()}.jsonl"
            print(f"seed {seed} start", flush=True)
            expected = list(schedule(seed))
            with path.open("x") as out, subprocess.Popen([BINARY, str(seed), "2000"],
                                                         text=True, stdout=subprocess.PIPE) as proc:
                for index, line in enumerate(proc.stdout, 1):
                    out.write(line)
                    out.flush()
                    require(index <= len(expected) and validate(json.loads(line)) == expected[index-1],
                            f"unexpected row {index} in {path}")
                    if index % 9 == 0:
                        print(f"seed {seed}  {index}/{len(expected)}", flush=True)
                require(proc.wait() == 0, f"benchmark failed at {path}")
            require(len(path.read_text().splitlines()) == len(expected), "missing measurements")
            require(binding() == chosen, "commit or executable changed")
            receipt_data = dict(before=preflight, after=check(), sha256=digest(path))
            path.replace(dest)
            record.write_text(json.dumps(receipt_data))
        files.append(dest)
    print(f"{len(load(files))} rows verified", flush=True)


if __name__ == "__main__":
    main()
