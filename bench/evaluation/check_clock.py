"""Exercise the short clock comparison, replay and recovery in a new directory."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess


BACKENDS = {"legacy": 7, "ss-stm": 1, "all": 8}


def check(binary, root, source, suite, backends):
    root.mkdir()
    groups, peers = {"smoke": (3, 18), "pool": (3 * BACKENDS[backends], 5)}[suite]

    def invoke(*args, valid=True):
        cmd = [binary, "controlled", "clock", *args]
        result = subprocess.run(cmd, capture_output=True, text=True)
        if result.returncode != int(not valid):
            raise RuntimeError(f"{cmd}\n{result.stdout}\n{result.stderr}")

    raw = root / "raw"
    params = ["--workers", "2"] if suite == "smoke" else ["--backends", backends]
    invoke("run", "--out", raw, "--clock", source, "--suite", suite,
           "--repetitions", "1", *params)
    invoke("verify", raw)
    replay = root / "replay.json"
    invoke("summarize", raw, "--out", replay)
    assert replay.read_bytes() == (raw / "summary.json").read_bytes()
    report = json.loads(replay.read_text())
    assert report["valid_groups"] == groups
    assert not report["failures_by_reason"]
    for cost in report["session_pair_costs"]:
        assert cost["instant"]["samples"] == 2048
        assert cost["tsc"]["samples"] == (2048 if source == "tsc" else 0)
    assert report["clock_failure_rate"] == (0 if source == "tsc" else None)
    for case in report["cases"]:
        assert len(case["paired"]) == peers
        for stride, group in case["groups"].items():
            assert len(group["rows"]) == peers
            for row in group["rows"]:
                count = row["requests"] // int(stride) if int(stride) else 0
                assert row["samples"] == count
                assert (row["p99_ns"] is None) == (count == 0)
                assert row["success_samples"] <= count
                assert (row["success_p99_ns"] is None) == (row["success_samples"] == 0)
    # A clocksource change must invalidate a whole group even when the
    # metadata checksum is correct. Only edit this test's fresh fixture.
    if source == "tsc":
        group = raw / "case-0000-8"
        inventory = group / "inventory.json"
        marker = group / "complete"
        before = inventory.read_bytes()
        checksum = marker.read_bytes()
        session = (group / "session.json").read_bytes()
        switched = json.loads(before)
        switched["after"]["source"] = "tsc"
        data = json.dumps(switched, ensure_ascii=False, separators=(",", ":")).encode()
        try:
            inventory.write_bytes(data)
            marker.write_text(hashlib.sha256(b"[" + session + b"," + data + b"]").hexdigest())
            path = root / "clock-change.json"
            invoke("summarize", raw, "--out", path, valid=False)
            result = json.loads(path.read_text())
            assert result["clock_failure_rows"] == peers
            assert result["clock_failure_rate"] == 1 / groups
            assert result["failures_by_reason"]["reference"]["rows"] == peers
            assert result["excluded_groups"] == 1
            assert not result["cases"][0]["groups"]["8"]["rows"]
            assert not result["cases"][0]["paired"]
        finally:
            inventory.write_bytes(before)
            marker.write_bytes(checksum)
    # Damage a single archive from this test. Recovery must rerun its peers,
    # keep the other groups byte-for-byte and preserve the original damage.
    broken = raw / "case-0000-8" / "00.json.zst"
    with broken.open("ab") as stream:
        stream.write(b"!")
    size = broken.stat().st_size
    invoke("verify", raw, valid=False)
    invalid = root / "invalid.json"
    invoke("summarize", raw, "--out", invalid, valid=False)
    failed = json.loads(invalid.read_text())
    assert failed["excluded_groups"] == 1 and not failed["cases"][0]["paired"]
    resumed = root / "resumed"
    invoke("resume", raw, "--out", resumed)
    invoke("verify", resumed)
    assert broken.stat().st_size == size
    for group in raw.glob("case-*"):
        if group != broken.parent:
            for path in group.iterdir():
                assert path.read_bytes() == (resumed / path.relative_to(raw)).read_bytes()
    print(f"{source} {suite}: verified {groups} groups, replay and recovery")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("root", type=Path)
    parser.add_argument("--clock", choices=["instant", "tsc"], default="instant")
    parser.add_argument("--suite", choices=["smoke", "pool"], default="smoke")
    parser.add_argument("--backends", choices=BACKENDS)
    args = parser.parse_args()
    if args.backends and args.suite != "pool":
        parser.error("--backends requires --suite pool")
    check(args.binary, args.root, args.clock, args.suite, args.backends or "legacy")
