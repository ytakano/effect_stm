"""Run I20 smoke and verify that recovery preserves complete groups."""
import argparse
import json
from pathlib import Path
import shutil

from smoke_archive import check_archive, extra_frame, invoke as run_command, make_plan

HERE = Path(__file__).resolve().parent
NORMAL = Path("target/pool/release/stm-bench")
DIAGNOSTIC = Path("target/pool-diagnostic/release/stm-bench")


def invoke(binary, *args, fail=False):
    return run_command(binary, "pool", *args, fail=fail).stdout


def recovery(root, count):
    original = root / "throughput"
    broken = root / "broken"
    shutil.copytree(original, broken)
    (broken / "group-0000/0.json.zst").unlink()
    shutil.copyfile(broken / "group-0001/0.json.zst", broken / "group-0001/1.json.zst")
    (broken / "group-0002/raw-0.json.zst").touch()
    (broken / "group-0003/complete.json").write_text("[")
    (broken / "group-0004/4.json.zst").write_bytes(b"broken")
    extra_frame(broken / "group-0005/0.json.zst", 0)
    invoke(NORMAL, "verify", broken, fail=True)
    report = invoke(NORMAL, "summarize", broken, "--out", root / "exclusions")
    if "6 excluded groups" not in report:
        raise RuntimeError(report)
    summaries = [json.loads(line) for line in (root / "exclusions/summary.jsonl").read_text().splitlines()]
    if len(summaries) != 60 * count or sum(row["valid"] == 0 for row in summaries) != 30:
        raise RuntimeError("missing fully excluded conditions")
    invoke(NORMAL, "resume", broken, "--out", broken / "child", fail=True)
    invoke(NORMAL, "summarize", broken, "--out", broken / "child", fail=True)
    if (broken / "child").exists():
        raise RuntimeError("nested output modified the original archive")
    recovered = root / "recovered"
    invoke(NORMAL, "resume", broken, "--out", recovered)
    invoke(NORMAL, "verify", recovered)
    retry = json.loads((recovered / "run.json").read_text())["remeasure"]
    if set(retry) != set("012345") or (broken / "group-0000/0.json.zst").exists():
        raise RuntimeError(f"wrong recovery units {retry}")
    for path in original.glob("group-*/*"):
        if int(path.parent.name[6:]) >= 6 and path.read_bytes() != (recovered / path.relative_to(original)).read_bytes():
            raise RuntimeError(f"recovery changed complete group {path}")
    print("Verified recovery of six damaged groups")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--workers", choices=["2", "7"], default="2")
    backends = {"legacy": 7, "ss-stm": 1, "all": 8}
    parser.add_argument("--backends", choices=backends, default="legacy")
    args = parser.parse_args()
    count = backends[args.backends]
    root = args.out
    root.mkdir()
    invoke(NORMAL, "plan", "--config", HERE / "pool.toml", "--storage-bytes", "1",
           "--out", root / "over-budget", fail=True)
    altered = root / "wrong-order.toml"
    altered.write_text((HERE / "pool.toml").read_text().replace("seq_cst", "relaxed"))
    invoke(NORMAL, "plan", "--config", altered, "--out", root / "changed", fail=True)
    runs = []
    for mode, rows in [("throughput", 60), ("latency", 100), ("diagnostic", 100)]:
        binary = DIAGNOSTIC if mode == "diagnostic" else NORMAL
        plan = root / f"{mode}-plan"
        run = root / mode
        make_plan(binary, "pool", plan, "--config", HERE / "pool.toml",
                  "--mode", mode, "--workers", args.workers, "--backends", args.backends)
        schedule = json.loads((plan / "plan.json").read_bytes())
        selected = {group["backend"] for group in schedule["groups"]}
        if (schedule["backends"] != args.backends or len(selected) != count
                or ("ss-stm" in selected) != (args.backends != "legacy")):
            raise RuntimeError("wrong backend selection")
        invoke(binary, "run", "--plan", plan, "--out", run)
        invoke(binary, "verify", run)
        check_archive(run, "pool", rows * count)
        runs.append(run)
    for name in ["tables", "replay"]:
        report = invoke(NORMAL, "summarize", *runs, "--out", root / name)
        if f"{52 * count} valid groups, 0 excluded groups" not in report:
            raise RuntimeError(report)
    for path in (root / "tables").iterdir():
        if path.read_bytes() != (root / "replay" / path.name).read_bytes():
            raise RuntimeError(f"replay mismatch {path}")
    invoke(NORMAL, "summarize", *runs, runs[0], "--out", root / "duplicate", fail=True)
    recovery(root, count)


if __name__ == "__main__":
    main()
