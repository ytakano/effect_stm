"""Check RQ1 pair recovery on a private copy of a completed smoke run."""

import argparse
import csv
import hashlib
import json
from pathlib import Path
import shutil
import subprocess


def check(condition, message):
    if not condition:
        raise SystemExit(message)


def snapshot(directory):
    return {p.relative_to(directory): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in directory.rglob("*") if p.is_file()}


def exercise(binary, source, out):
    def invoke(*args, reject=False):
        result = subprocess.run([binary, "codegen", *args], check=False)
        check(result.returncode == (1 if reject else 0), f"unexpected status for {args}")

    invoke("verify", source)
    plan = json.loads((source / "plan.json").read_bytes())
    check(plan["stage"] == "smoke", "expected a completed smoke run")
    check(not out.resolve().is_relative_to(source.resolve()), "output inside measurement")
    out.mkdir()
    prior = out / "interrupted"
    recovered = out / "recovered"
    shutil.copytree(source, prior)

    # One faulty pair per workload. Keep the original evidence intact.
    (prior / "pair-00/1.json").unlink()
    pair = prior / "pair-12"
    shutil.copyfile(pair / "0.json", pair / "extra.json")
    pair = prior / "pair-24"
    first, second = (pair / "0.json").read_bytes(), (pair / "1.json").read_bytes()
    (pair / "0.json").write_bytes(second)
    (pair / "1.json").write_bytes(first)
    inventory = pair / "complete.json"
    inventory.write_text(json.dumps(json.loads(inventory.read_bytes())[::-1]))
    (prior / "pair-36/0.json").write_bytes(b"{")
    (prior / "pair-48/complete.json").unlink()
    before = snapshot(prior)
    invoke("verify", prior, reject=True)
    invoke("summarize", prior, "--out", out / "excluded")
    with (out / "excluded/summary.csv").open(newline="") as f:
        rows = list(csv.DictReader(f))
    check(len(rows) == 5 and all((r["valid"], r["excluded"]) == ("11", "1") for r in rows),
          "unexpected exclusion counts")

    invoke("resume", prior, "--out", recovered)
    invoke("verify", recovered)
    check(before == snapshot(prior), "recovery changed its input")
    invalid = {0, 12, 24, 36, 48}
    log = json.loads((recovered / "run.json").read_bytes())
    check(set(map(int, log["remeasure"])) == invalid, "wrong pairs remeasured")
    for i in set(range(60)) - invalid:
        name = f"pair-{i:02}"
        check(snapshot(prior / name) == snapshot(recovered / name), f"changed {name}")
    for table in ("tables", "replay"):
        invoke("summarize", recovered, "--out", out / table)
    check(snapshot(out / "tables") == snapshot(out / "replay"), "unstable summaries")
    print("Five pairs recovered, 55 unchanged, summaries identical.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/codegen/release/stm-bench"))
    options = parser.parse_args()
    exercise(options.binary, options.source, options.out)
