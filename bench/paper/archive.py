"""Append-only round journal with deterministic recovery and trace replay."""
import gzip
import hashlib
import json
import os
import re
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


def sync_directory(path):
    fd = os.open(path, os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def publish(path, data):
    if not path.parent.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        sync_directory(path.parent.parent)
    with NamedTemporaryFile(dir=path.parent, delete=False, prefix=".partial-") as tmp:
        tmp.write(data)
        tmp.flush()
        os.fsync(tmp.fileno())
    tmp_path = Path(tmp.name)
    try:
        os.link(tmp_path, path)
    finally:
        tmp_path.unlink()
    sync_directory(path.parent)


def save(path, record):
    raw = packed(record)
    publish(path, gzip.compress(sha(raw).encode() + b"\n" + raw, compresslevel=3, mtime=0))


def read(path):
    signature, body = gzip.decompress(path.read_bytes()).split(b"\n", 1)
    require(signature.decode() == sha(body), f"digest mismatch {path}")
    return json.loads(body)


def timing_summary(row):
    return (pooled([row], row["case"]["mode"]) if row["status"] == "complete" else {})


def journal_files(root, folder):
    directory = root/folder
    require(not directory.is_symlink(), f"linked {folder} directory")
    if not directory.exists():
        return []
    # Only the hard link to the canonical name commits a journal entry.
    paths = []
    for path in directory.iterdir():
        if re.fullmatch(r"\.partial-[\w-]+", path.name):
            continue
        require(re.fullmatch(r"[0-9]{6}\.gz", path.name) and not path.is_symlink()
                and path.is_file(), f"invalid {folder} file")
        paths.append(path)
    return sorted(paths)


def pending_file(root):
    # Only one issuer publishes rounds under the measurement lock.
    paths = journal_files(root, "pending")
    require(len(paths) <= 1, "multiple pending decisions")
    return paths[0] if paths else None


def split_round(rec):
    row = rec["row"]
    summary = timing_summary(row)
    h = row["hist"].copy()
    bins = h.pop("bins")
    require("digest" not in h and "summary" not in rec and bool(bins) == bool(h["n"]),
            "invalid unsplit round")
    if bins:
        h["digest"] = sha(packed(bins))
    return rec | dict(row=row | dict(hist=h), summary=summary), bins


def finish_pending(root, pending, permanent, bins):
    """Publish both parts durably before forgetting the full decision."""
    path = root/"rounds"/pending.name
    digest = permanent["row"]["hist"]["digest"]
    temp = root/"histograms"/(digest+".gz")
    for part in (path, temp):
        require(not part.parent.is_symlink() and not part.is_symlink(), "linked journal file")
    if path.exists():
        require(packed(read(path)) == packed(permanent), "different existing round")
        require(temp.exists(), "missing published histogram")
        sync_directory(path.parent)
    if temp.exists():
        require(packed(read(temp)) == packed(bins), "different histogram under the same name")
        sync_directory(temp.parent)
    else:
        save(temp, bins)
    if not path.exists():
        save(path, permanent)
    pending.unlink()
    sync_directory(pending.parent)


def record_round(root, rec):
    """Journal the full decision before publishing a disposable histogram."""
    ordinal = rec["ordinal"]
    require(type(ordinal) is int and 0 <= ordinal < 10**6, "invalid ordinal")
    name = f"{ordinal:06}.gz"
    require(not (root/"seal.gz").exists(), "finalized series")
    require(pending_file(root) is None, "unresolved pending decision")
    require(not (root/"rounds"/name).exists(), "round already exists")
    permanent, bins = split_round(rec)
    if not bins:
        save(root/"rounds"/name, permanent)
        return
    pending = root/"pending"/name
    save(pending, rec)
    finish_pending(root, pending, permanent, bins)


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


def manual_review(row):
    """Require a diagnosis for a missing interval or a coincident workload failure."""
    return row.get("work_status") != "complete" or "uncovered RAW interval" in row["clock_error"]


def check_decision(item, row, *, reviewed=False):
    if row["status"] == "environment":
        reason = row["clock_error"]
        require(reviewed == manual_review(row)
                and reason.startswith(("uncheckable:", "inconsistent:", "reference:"))
                and "capacity" not in reason.lower(), "investigate environment or clock capacity")
    else:
        require(not reviewed and row["status"] in ("complete", "exhausted", "timeout"),
                f"unrecognized {item['phase']} decision")


def review_note(rec, reason):
    """Bind the diagnosis to one immutable, clock-invalid round before restoring its bins."""
    row = rec["row"]
    require(row["status"] == "environment" and rec["attempt"] < 4 and row["traces"]
            and isinstance(reason, str) and reason.strip() and len(reason) <= 1024,
            "ineligible clock review")
    check_decision(rec["item"], row, reviewed=True)
    return dict(ordinal=rec["ordinal"], id=rec["item"]["id"], round_sha256=sha(packed(rec)),
                clock_error=row["clock_error"], work_status=row["work_status"], diagnosis=reason)


def confirm_review(binary, rec, calibration):
    """Only a reproducible clock rejection can justify a retake."""
    result = subprocess.run([binary, "replay"], input=packed(evidence(rec["row"], calibration))+b"\n",
                            capture_output=True, timeout=60)
    require(result.returncode == 1 and result.stderr.decode().strip() == "Error: "+rec["row"]["clock_error"],
            "clock rejection could not be reproduced")


def inspect(root, binary=None, *, complete=True, retain=True):
    """Only a committed prefix is legal. Keep all invalid attempts."""
    require(pending_file(root) is None, "unresolved pending decision")
    return _inspect(root, binary, read(root/"manifest.gz"), complete, retain, None)


def resume(root, binary, manifest):
    """Only the runner holding the measurement lock may complete publication."""
    pending = pending_file(root)
    if not (root/"manifest.gz").exists():
        require(pending is None, "pending decision without manifest")
        save(root/"manifest.gz", manifest)
    m = read(root/"manifest.gz")
    require(packed(m) == packed(manifest), "changed campaign")
    require(pending is None or m.get("format") == 2, "unsupported pending format")
    return _inspect(root, binary, m, False, False, pending)


def _inspect(root, binary, m, complete, retain, pending):
    require(not (root/"seal.gz").exists(), "finalized series, use the published tables")
    require("kmeans" not in m or m["kmeans"] is True, "invalid K-means series marker")
    require("scaling" not in m or m["scaling"] is True, "invalid scaling series marker")
    kmeans = m.get("kmeans", False)
    scaling = m.get("scaling", False)
    plan = schedule(m["stage"], kmeans=kmeans, scaling=scaling)
    require(m["plan"] == plan, "different schedule")
    series = sha(packed(m))
    hashes = dict(m["inputs"])
    sessions = {}
    records, invalid = {}, defaultdict(list)
    histograms = set()
    paths = journal_files(root, "rounds")
    reviews = {p.name: p for p in journal_files(root, "reviews")}
    if pending is not None:
        # A crash may also leave the last round fully published. Compare it
        # against the pending decision before removing the latter.
        if paths and paths[-1].name == pending.name:
            paths.pop()
        paths.append(pending)
    batch, batch_bytes = [], 0
    invalid_session = None
    for ordinal, path in enumerate(paths):
        rec = read(path)
        require(type(rec["ordinal"]) is int and rec["ordinal"] == ordinal
                and path.name == f"{ordinal:06}.gz",
                "missing or duplicate execution")
        index = len(records)
        require(index < len(plan) and rec["item"] == plan[index]
                and rec["series"] == series, "different measurement")
        session = rec["session"]
        require(re.fullmatch("[0-9a-f]{64}", session), "invalid session name")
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
        reviewed = path.name in reviews
        if reviewed:
            note = read(reviews.pop(path.name))
            require(path != pending and note == review_note(rec, note["diagnosis"]),
                    "different clock review")
            if binary:
                confirm_review(binary, rec, sessions[session]["calibration"])
        if path == pending:
            permanent, bins = split_round(rec)
            require(bins, "pending decision without histogram")
            histograms.add(permanent["row"]["hist"]["digest"]+".gz")
        elif m.get("format") == 2:
            if "digest" in row["hist"]:
                histograms.add(row["hist"]["digest"]+".gz")
            restore_round(root, rec)
        require(type(rec["attempt"]) is int and rec["attempt"] == len(invalid[index])+1 <= 4,
                "retake bound")
        validate(row, specification(item, m), m["stage"] == "diagnostic",
                 kmeans=kmeans, scaling=scaling,
                 initial_series=not (kmeans or scaling) and m.get("build", {}).get("binary") ==
                 "e5c8899f905dba8b3f495f748120a1582ad78b60333736f6c4cb2ff062bc8a67")
        remember(hashes, row)
        if path == pending:
            # Preserve even terminal decisions before applying retake rules.
            sync_directory(pending.parent)
            finish_pending(root, pending, permanent, bins)
        check_decision(item, row, reviewed=reviewed)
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
    require(not reviews, "orphan clock review")
    if binary:
        replay(binary, batch)
    if m.get("format") == 2:
        directory = root/"histograms"
        require(not directory.is_symlink(), "linked histogram directory")
        for path in directory.glob("*.gz"):
            require(not path.is_symlink() and path.name in histograms,
                    f"unrecognized histogram {path}")
    if complete:
        require(len(records) == len(plan), f"incomplete: {len(records)}/{len(plan)}")
    return m, records, invalid, hashes
