"""Run I20 smoke and verify that recovery preserves complete groups."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess

HERE = Path(__file__).resolve().parent
NORMAL = Path("target/pool/release/stm-bench")
DIAGNOSTIC = Path("target/pool-diagnostic/release/stm-bench")


def invoke(binary, *args, fail=False):
    result = subprocess.run([binary, "pool", *args], capture_output=True, text=True)
    if (result.returncode == 0) == fail or result.returncode < 0:
        raise RuntimeError(f"{args} returned {result.returncode} {result.stdout} {result.stderr}")
    return result.stdout


def recovery(root):
    original = root / "throughput"
    broken = root / "broken"
    shutil.copytree(original, broken)
    (broken / "group-0000/0.json.zst").unlink()
    shutil.copyfile(broken / "group-0001/0.json.zst", broken / "group-0001/1.json.zst")
    (broken / "group-0002/duplicate").touch()
    (broken / "group-0003/complete.json").write_text("[")
    (broken / "group-0004/4.json.zst").write_bytes(b"broken")
    invoke(NORMAL, "verify", broken, fail=True)
    report = invoke(NORMAL, "summarize", broken, "--out", root / "exclusions")
    if "5 excluded groups" not in report:
        raise RuntimeError(report)
    summaries = [json.loads(line) for line in (root / "exclusions/summary.jsonl").read_text().splitlines()]
    if len(summaries) != 420 or sum(row["valid"] == 0 for row in summaries) != 25:
        raise RuntimeError("missing fully excluded conditions")
    invoke(NORMAL, "resume", broken, "--out", broken / "child", fail=True)
    invoke(NORMAL, "summarize", broken, "--out", broken / "child", fail=True)
    if (broken / "child").exists():
        raise RuntimeError("nested output modified the original archive")
    recovered = root / "recovered"
    invoke(NORMAL, "resume", broken, "--out", recovered)
    invoke(NORMAL, "verify", recovered)
    retry = json.loads((recovered / "run.json").read_text())["remeasure"]
    if set(retry) != set("01234") or (broken / "group-0000/0.json.zst").exists():
        raise RuntimeError(f"wrong recovery units {retry}")
    for path in original.glob("group-*/*"):
        if int(path.parent.name[6:]) >= 5 and path.read_bytes() != (recovered / path.relative_to(original)).read_bytes():
            raise RuntimeError(f"recovery changed complete group {path}")
    print("Verified recovery of five damaged groups")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--workers", choices=["2", "7"], default="2")
    args = parser.parse_args()
    root = args.out
    root.mkdir()
    invoke(NORMAL, "plan", "--config", HERE / "pool.toml", "--storage-bytes", "1",
           "--out", root / "over-budget", fail=True)
    altered = root / "wrong-order.toml"
    altered.write_text((HERE / "pool.toml").read_text().replace("seq_cst", "relaxed"))
    invoke(NORMAL, "plan", "--config", altered, "--out", root / "changed", fail=True)
    runs = []
    for mode, rows in [("throughput", 420), ("latency", 700), ("diagnostic", 700)]:
        binary = DIAGNOSTIC if mode == "diagnostic" else NORMAL
        plan = root / f"{mode}-plan"
        run = root / mode
        invoke(binary, "plan", "--config", HERE / "pool.toml", "--mode", mode,
               "--workers", args.workers, "--out", plan)
        invoke(binary, "verify-plan", plan)
        invoke(binary, "run", "--plan", plan, "--out", run)
        invoke(binary, "verify", run)
        if len(list(run.glob("group-*/*.json.zst"))) != rows:
            raise RuntimeError(f"incorrect {mode} row count")
        print(f"Verified {mode} {rows} rows", flush=True)
        runs.append(run)
    for name in ["tables", "replay"]:
        report = invoke(NORMAL, "summarize", *runs, "--out", root / name)
        if "364 valid groups, 0 excluded groups" not in report:
            raise RuntimeError(report)
    for path in (root / "tables").iterdir():
        if path.read_bytes() != (root / "replay" / path.name).read_bytes():
            raise RuntimeError(f"replay mismatch {path}")
    invoke(NORMAL, "summarize", *runs, runs[0], "--out", root / "duplicate", fail=True)
    recovery(root)


if __name__ == "__main__":
    main()
