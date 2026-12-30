"""Append-only round journal with deterministic recovery and trace replay."""
import gzip
import hashlib
import json
import os
import subprocess
from collections import defaultdict
from pathlib import Path
from tempfile import NamedTemporaryFile

from .schedule import schedule
from .stats import require
from .verify import validate


def packed(value):
    return json.dumps(value, allow_nan=False, sort_keys=True, separators=(",", ":")).encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def publish(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with NamedTemporaryFile(dir=path.parent, delete=False, prefix=".partial-") as tmp:
        tmp.write(data)
        tmp.flush()
        os.fsync(tmp.fileno())
    tmp_path = Path(tmp.name)
    try:
        os.link(tmp_path, path)
    finally:
        tmp_path.unlink()
    fd = os.open(path.parent, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def save(path, record):
    raw = packed(record)
    publish(path, gzip.compress(sha(raw).encode() + b"\n" + raw, compresslevel=3, mtime=0))


def read(path):
    signature, body = gzip.decompress(path.read_bytes()).split(b"\n", 1)
    require(signature.decode() == sha(body), f"digest mismatch {path}")
    return json.loads(body)


def specification(item, manifest):
    stage = manifest["stage"]
    return dict(app=item["app"], engine=item["engine"], workers=item["workers"],
                mode="task" if stage == "diagnostic" else item["mode"],
                smoke=stage == "smoke", audit=False,
                timeout=manifest["timeouts"].get(item["app"]+"-"+item["mode"], 3600))


def remember(hashes, row):
    app = row["case"]["app"]
    digest = row["input_sha256"]
    require(hashes.setdefault(app, digest) == digest, f"input changed: {app}")


def evidence(row, calibration):
    requests = [1]
    if row["case"]["mode"] == "tx":
        requests.extend(w["requests"] for w in row["workers"])
    return dict(calibration=calibration, requests=requests, traces=row["traces"],
                control_ticks=row["control_ticks"], elapsed_ns=row["elapsed_ns"])


def replay(binary, batch):
    if batch:
        subprocess.run([binary, "replay"], input=b"".join(batch),
                       check=True)
        batch.clear()


def check_decision(item, row):
    if row["status"] == "environment":
        reason = row["clock_error"]
        require(reason.startswith(("uncheckable:", "inconsistent:", "reference:"))
                and "Capacity" not in reason, "investigate environment or clock capacity")
    elif item["phase"] == "warm":
        require(row["status"] == "complete", "incomplete warm-up, stop before the study")


def inspect(root, binary=None, *, complete=True, retain=True):
    """Only a committed prefix is legal. Keep all invalid attempts."""
    m = read(root / "manifest.gz")
    plan = schedule(m["stage"])
    require(m["plan"] == plan, "different schedule")
    series = sha(packed(m))
    hashes = dict(m["inputs"])
    sessions = {}
    records, invalid = {}, defaultdict(list)
    paths = sorted((root / "rounds").glob("*.gz"))
    batch, batch_bytes = [], 0
    invalid_session = None
    for ordinal, path in enumerate(paths):
        rec = read(path)
        require(rec["ordinal"] == ordinal and path.name == f"{ordinal:06}.gz",
                "missing or duplicate execution")
        index = len(records)
        require(index < len(plan) and rec["item"] == plan[index]
                and rec["series"] == series, "different measurement")
        session = rec["session"]
        require(session != invalid_session, "missing recalibration")
        if session not in sessions:
            data = read(root / "sessions" / f"{session}.gz")
            require(sha(packed(data)) == session and data["series"] == series, "wrong session")
            # An interrupted process may lack the final snapshot. Each
            # published round has already passed its own postflight checks.
            end = root / "end" / f"{session}.gz"
            if end.exists():
                final = read(end)
                require(final["after"]["ok"] and final["watchdog"] == data["watchdog"],
                        "failed session postflight")
            sessions[session] = data
        row, item = rec["row"], rec["item"]
        require(rec["attempt"] == len(invalid[index])+1 <= 4, "retake bound")
        validate(row, specification(item, m), m["stage"] == "diagnostic",
                 initial_series=m.get("build", {}).get("binary") ==
                 "e5c8899f905dba8b3f495f748120a1582ad78b60333736f6c4cb2ff062bc8a67")
        remember(hashes, row)
        check_decision(item, row)
        if row["status"] == "environment":
            invalid[index].append(row["clock_error"])
            invalid_session = session
            continue
        if binary and row["traces"]:
            line = packed(evidence(row, sessions[session]["calibration"]))+b"\n"
            if len(batch) == 64 or batch_bytes + len(line) > 8*1024**2:
                replay(binary, batch)
                batch_bytes = 0
            batch.append(line)
            batch_bytes += len(line)
        row.pop("traces")
        records[index] = rec if retain else None
    if binary:
        replay(binary, batch)
    if complete:
        require(len(records) == len(plan), f"incomplete: {len(records)}/{len(plan)}")
    return m, records, invalid, hashes
