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
from .stats import pooled, require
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


def timing_summary(row):
    return (pooled([row], row["case"]["mode"]) if row["status"] == "complete" else {})


def record_round(root, rec):
    """Keep permanent clock evidence independent of disposable histograms."""
    row = rec["row"]
    summary = timing_summary(row)
    h = row["hist"].copy()
    bins = h.pop("bins")
    if bins:
        h["digest"] = sha(packed(bins))
        temp = root/"histograms"/(h["digest"]+".gz")
        if temp.exists():
            require(packed(read(temp)) == packed(bins), "different histogram under the same name")
        else:
            save(temp, bins)
    save(root/"rounds"/f'{rec["ordinal"]:06}.gz',
         rec | dict(row=row | dict(hist=h), summary=summary))


def restore_round(root, rec):
    h = rec["row"]["hist"]
    digest = h.pop("digest", None)
    require("bins" not in h and bool(digest) == bool(h["n"]), "wrong histogram reference")
    if digest:
        require(len(digest) == 64 and all(c in "0123456789abcdef" for c in digest),
                "invalid histogram name")
        bins = read(root/"histograms"/(digest+".gz"))
        require(sha(packed(bins)) == digest, "histogram digest mismatch")
        h["bins"] = bins
    else:
        h["bins"] = []
    require(rec["summary"] == timing_summary(rec["row"]), "different round statistics")


def margin(a, b, c):
    """Independently reconstruct the integer error budget for one accepted pair."""
    hz, cfg = c["hz"], c["config"]

    def bracket(sample):
        lo, hi = sample["before"]["ticks"], sample["after"]["ticks"]
        half = (hi-lo+1)//2
        return (lo+hi)//2, (half*10**9+hz-1)//hz

    start, first = bracket(a)
    finish, last = bracket(b)
    elapsed = ((finish-start)*10**9+hz//2)//hz
    raw = b["raw"]-a["raw"]
    fixed = cfg["fixed_error_ns"] + 2*c["capabilities"]["resolution_ns"] + 1
    drift = (raw*cfg["tolerance_ppm"]+999_999)//10**6
    space = fixed+first+last+drift-abs(elapsed-raw)
    require(space >= 0 and finish >= start and raw >= 0, "inconsistent clock pair")
    return space


def clock_summary(traces, calibration):
    cores = {c["cpu"]: c for c in calibration}
    points, rejected, longest, peak = 0, 0, 0, 0
    slack = None
    for trace in traces:
        cal = cores[trace["cpu"]]
        require((cal["hz"], cal["config"]) == (trace["hz"], trace["config"]), "wrong clock")
        last = trace["anchor"]
        first = None
        start = points
        for sample in trace["inspections"]:
            b = sample["sample"]
            ticks = abs(b["after"]["ticks"]-b["before"]["ticks"])
            if ticks*10**9 > trace["config"]["max_width_ns"]*trace["hz"]:
                rejected += 1
                continue
            points += 1
            room = margin(last, b, cal)
            slack = room if slack is None else min(slack, room)
            if first is not None:
                longest = max(longest, b["raw"]-last["raw"])
                slack = min(slack, margin(first, b, cal))
            else:
                first = b
            last = b
        require(points-start == trace["accepted"] >= 2, "different accepted clock count")
        peak = max(peak, points-start)
    return dict(clock_points=points, wide_reads=rejected, max_gap_ns=longest,
                max_cpu_points=peak, min_margin_ns=slack)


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
        require(row.get("work_status") == "complete" and "uncovered RAW interval" not in reason
                and reason.startswith(("uncheckable:", "inconsistent:", "reference:"))
                and "Capacity" not in reason, "investigate environment or clock capacity")
    elif item["phase"] == "warm":
        require(row["status"] == "complete", "incomplete warm-up, stop before the study")


def inspect(root, binary=None, *, complete=True, retain=True):
    """Only a committed prefix is legal. Keep all invalid attempts."""
    require(not (root/"seal.gz").exists(), "finalized series, use the published tables")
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
        if m.get("format") == 2:
            restore_round(root, rec)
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
        traces = row.pop("traces")
        if retain and traces and m.get("format") == 2:
            rec["clock"] = clock_summary(traces, sessions[session]["calibration"])
        records[index] = rec if retain else None
    if binary:
        replay(binary, batch)
    if complete:
        require(len(records) == len(plan), f"incomplete: {len(records)}/{len(plan)}")
    return m, records, invalid, hashes
