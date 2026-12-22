"""Exercise a release smoke run, interruption, and the separate recording audit."""
import argparse
import json
import os
from pathlib import Path
import resource
import shutil

from smoke_archive import check_archive, decompress, extra_frame, invoke, make_plan

HERE = Path(__file__).resolve().parent


def audit(root, binary, plan, mode, rows):
    # Allocation interposition is scoped to the traced benchmark process.
    lib = root / "recording.so"
    log = root / f"{mode}.trace"
    invoke("strace", "-f", "-qq", "-e", "trace=%file,%desc,%memory,getrusage",
           "-o", log, "-E", f"LD_PRELOAD={lib.resolve()}", "-E", f"I19_WINDOWS={rows}",
           binary, "controlled", "run", "--plan", plan, "--out", root / mode)
    active = False
    count = 0
    with log.open() as lines:
        for line in lines:
            if "getrusage(RUSAGE_SELF," in line:
                active = not active
                count += 1
            elif active:
                raise RuntimeError(f"unexpected I/O or mapping in timed interval: {line}")
    if active or count != 2 * rows:
        raise RuntimeError(f"expected {rows} complete timed intervals, got {count} boundaries")
    print(mode, rows, "intervals free of allocator calls and file I/O")


def check_recovery(root, binary, plan):
    command = [binary, "controlled"]
    original = root / "throughput"
    broken = root / "interrupted"
    shutil.copytree(original, broken)
    # A missing row, a switched job, a duplicate and an interrupted inventory.
    (broken / "group-0000/08.json.zst").unlink()
    shutil.copyfile(broken / "group-0001/00.json.zst", broken / "group-0001/01.json.zst")
    shutil.copyfile(broken / "group-0002/02.json.zst", broken / "group-0002/extra.json.zst")
    (broken / "group-0003/complete.json").write_text("[")
    extra_frame(broken / "group-0005/00.json.zst", 0)
    invoke(*command, "verify", broken, fail=True)
    invoke(*command, "summarize", broken, "--out", root / "partial")
    invoke(*command, "run", "--plan", plan, "--out", plan / "child", fail=True)
    if (plan / "child").exists():
        raise RuntimeError("run modified its source plan")
    for action in ("resume", "summarize"):
        invoke(*command, action, broken, "--out", broken / "child", fail=True)
        if (broken / "child").exists():
            raise RuntimeError(f"{action} modified the source archive")
    recovered = root / "recovered"
    invoke(*command, "resume", broken, "--out", recovered)
    invoke(*command, "verify", recovered)
    retry = json.loads((recovered / "run.json").read_text())["remeasure"]
    if set(retry) != {"0", "1", "2", "3", "5"}:
        raise RuntimeError(f"wrong recovery units {retry}")
    for f in (original / "group-0004").iterdir():
        if f.read_bytes() != (recovered / "group-0004" / f.name).read_bytes():
            raise RuntimeError("changed complete group")
    if (broken / "group-0000/08.json.zst").exists():
        raise RuntimeError("recovery changed original data")
    invoke(*command, "run", "--plan", plan, "--out", root / "no-lock", fail=True,
           preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_MEMLOCK, (0, 0)))
    fault = root / "page-fault"
    invoke(*command, "run", "--plan", plan, "--out", fault, fail=True,
           env=dict(os.environ, LD_PRELOAD=str((root / "recording.so").resolve()),
                    I19_INJECT_FAULT="1", I19_WINDOWS="1"))
    for path, message in [(fault, "page faults"), (root / "no-lock", "RLIMIT_MEMLOCK")]:
        record = json.loads(decompress(path / "group-0000/00.anomaly.json.zst"))
        counts = record["measurement"]["recorded"]
        if (message not in record["measurement"]["error"] or not record["inputs"]
                or sum(counts) != len(record["responses"]) or bool(sum(counts)) != (path == fault)):
            raise RuntimeError("missing investigation record")
    # A corrupt recovery header invalidates the run even with intact row files.
    (recovered / "run.json").write_text("{}")
    invoke(*command, "verify", recovered, fail=True)
    # Combine with an interrupted run from a different seed and count. Matching
    # a condition's count is mandatory even if no seed appears in both sets.
    other = root / "different-q"
    config = root / "different-q.toml"
    config.write_text((HERE / "smoke.toml").read_text().replace("= 16", "= 12").replace("= 101", "= 102"))
    make_plan(*command, other, "--config", config)
    (other / "run.json").write_text(json.dumps({
        "plan": (other / "plan.sha256").read_text(), "prior": None, "remeasure": {},
    }))
    bad = invoke(*command, "summarize", original, other, "--out", root / "mixed", fail=True)
    if "different request counts" not in bad.stderr:
        raise RuntimeError("missing cross-seed count validation")
    print("interruption, recovery, residency and fault detection passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    parser.add_argument("--audit", action="store_true")
    args = parser.parse_args()
    root = args.out
    root.mkdir()
    invoke("cc", "-O2", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
           HERE / "recording.c", "-o", root / "recording.so")
    regular = Path("target/controlled/release/stm-bench")
    invoke(regular, "controlled", "plan", "--config", HERE / "smoke.toml",
           "--storage-bytes", "1", "--out", root / "over-budget", fail=True)
    tiny = root / "tiny-plan"
    make_plan(regular, "controlled", tiny, "--config", HERE / "smoke.toml",
              "--mode", "latency", "--latency-row-bytes", "1")
    oversized = root / "oversized"
    failure = invoke(regular, "controlled", "run", "--plan", tiny, "--out", oversized, fail=True)
    group = oversized / "group-0000"
    if ("exceeds compressed budget" not in failure.stderr or (group / "complete.json").exists()
            or not json.loads(decompress(group / "00.json.zst"))["row"]["workers"]):
        raise RuntimeError("missing oversized row or group marked complete")
    invoke(regular, "controlled", "verify", oversized, fail=True)
    runs = []
    for mode in ["throughput", "latency", "diagnostic"]:
        binary = Path("target/controlled-diagnostic/release/stm-bench") if mode == "diagnostic" else regular
        plan = root / f"{mode}-plan"
        run = root / mode
        make_plan(binary, "controlled", plan, "--config", HERE / "smoke.toml", "--mode", mode)
        if args.audit:
            audit(root, binary, plan, mode, 480)
        else:
            invoke(binary, "controlled", "run", "--plan", plan, "--out", run)
        invoke(binary, "controlled", "verify", run)
        check_archive(run, "controlled", 480)
        runs.append(run)
    for name in ["combined", "replayed"]:
        invoke(regular, "controlled", "summarize", *runs, "--out", root / name)
    for f in (root / "combined").iterdir():
        if f.read_bytes() != (root / "replayed" / f.name).read_bytes():
            raise RuntimeError(f"replay mismatch: {f.name}")
    check_recovery(root, regular, root / "throughput-plan")
    print("verified and reproduced three modes of 480 rows each")


if __name__ == "__main__":
    main()
