"""Validate the frozen order, underlying worker results and paired evidence."""
import hashlib
import json
import math
from pathlib import Path

from .matrix import LIMITS, commands, schedule

BASE = Path("bench/applications")
BUILD = Path("target/application-build/release")
METER = BUILD / "app-measure"
BINS = {x: BUILD / f"{x}-eval" for x in ("graph", "honeycomb")}
STATUS = {"ok", "retry_limit", "unsupported", "capacity", "unreached", "initial"}
COMPLETE = {"ok", "initial", "unreached"}
DYNAMIC = {"interrupts", "softirqs", "tctl_millidegrees_c", "swap_pages", "utc"}


def require(test, reason):
    if not test:
        raise ValueError(reason)


def unique(entries):
    d = dict(entries)
    require(len(d) == len(entries), "duplicate JSON field")
    return d


def decode(data):
    def finite(token):
        result = float(token)
        require(math.isfinite(result), "non-finite number")
        return result
    return json.loads(data, object_pairs_hook=unique, parse_float=finite, parse_constant=finite)


def encode(data):
    return json.dumps(data, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)


def digest(obj):
    return hashlib.sha256(encode(obj).encode()).hexdigest()


def file_hash(path):
    with Path(path).open("rb") as fp:
        return hashlib.file_digest(fp, "sha256").hexdigest()


def seal(obj):
    return dict(obj, checksum=digest(obj))


def unseal(obj):
    clean = {k: v for k, v in obj.items() if k != "checksum"}
    require(obj.get("checksum") == digest(clean), "record checksum mismatch")
    return clean


def freeze(target, stage, batch, eligible, metadata):
    jobs = schedule(target, stage, batch, eligible)
    return seal(dict(schema=1, target=target, stage=stage, batch=batch, eligible=eligible,
                     metadata=metadata, limits=LIMITS, count=len(jobs), jobs=jobs))


def manifest(root):
    data = decode((root / "manifest.json").read_text())
    unseal(data)
    require(data["schema"] == 1 and data["limits"] == LIMITS, "wrong schema or limits")
    jobs = schedule(data["target"], data["stage"], data["batch"], data["eligible"])
    require(len(jobs) == data["count"] and digest(jobs) == digest(data["jobs"]), "plan changed")
    return data


def fixed(env):
    require(env.get("ok") and not env["errors"] and env["clocksource"] == "hpet", "HX90 setup")
    return {k: v for k, v in env.items() if k not in DYNAMIC}


def environments(checks, names, expected, required=True):
    """An interrupted launch with no closing snapshot cannot qualify earlier rows."""
    pairs = {}
    for direction in ("before", "after"):
        prefix = direction + "-"
        stamps = set()
        for name in names:
            if not name.startswith(prefix):
                continue
            stamp = name.removeprefix(prefix).removesuffix(".json")
            require(stamp.isdecimal() and name == prefix + stamp + ".json", "bad snapshot name")
            require(fixed(decode((checks/name).read_text())) == expected, "environment drift")
            stamps.add(stamp)
        pairs[direction] = stamps
    require(pairs["before"] == pairs["after"] and (not required or pairs["before"]),
            "unpaired or missing environment evidence, start a new run")


def integer(x):
    return type(x) is int and x >= 0


def quality(data):
    observations = data["quality"]
    require(bool(observations), "missing quality")
    for i, q in enumerate(observations):
        require(q["degenerate"] == 0 and 0 < q["min_angle"] <= q["p05"] <= 180 and
                q["excess"] >= 0 and integer(q["elapsed_ns"]) and integer(q["flips"])
                and integer(q["below"]), "invalid mesh quality")
        if i:
            require(q["elapsed_ns"] >= observations[i-1]["elapsed_ns"], "quality time reversal")
    target = observations[0]["excess"] * (1 if data["shape"] == "regular" else .70)
    require(1 <= len(observations) <= 6 and len(observations) == data["passes"]+1,
            "wrong pass count")
    require(all(math.isclose(q["goal"], target, rel_tol=1e-12) for q in observations), "wrong goal")
    require(observations[-1]["flips"] == data["changes"], "flip count")
    if data["status"] in COMPLETE:
        hit = [i for i, q in enumerate(observations) if q["excess"] <= q["goal"]]
        reason = ("initial" if hit[0] == 0 else "ok") if hit else "unreached"
        require(reason == data["status"] and (hit == [len(observations)-1] if hit else len(observations) == 6),
                "wrong completion status or stop rule")
    return observations


def check_result(spec, data, seen, external=False):
    for k, v in spec.items():
        require(k in data and encode(v) == encode(data[k]), f"wrong {k}, expected {v}, got {data.get(k)}")
    status = data["status"]
    require(status in STATUS, f"invalid response: {status}")
    if status == "unsupported":
        require(data.get("fallback"), "missing inapplicability reason")
        return
    require(status != "retry_limit" or data["retry_limits"] > 0, "missing retry limit")
    require(data["invariants"] is True, "invariant failure")
    require(status not in ("initial", "unreached") or spec["case"] == "h2", "invalid quality classification")
    method = spec["method"]
    for k in ("requests", "changes", "rejected", "retry_limits", "attempts", "conflicts",
              "init_ns", "process_ns", "groups", "group_words"):
        require(integer(data[k]) or data[k] is None, f"invalid {k}")
    expected = {"tl2":"tl2-bounded-64", "norec":"norec-bounded-64", "ss-auto":"ss-stm-grouped-64",
                "ss-identity":"ss-stm-grouped-64", "ss-cell":"ss-stm-64"}
    require(data.get("backend_id", data.get("backend")) == expected.get(method), "backend id")
    if method in expected:
        require(data.get("attempt_limit", 8) == 8 and data.get("version_bits", 64) == 64, "STM policy")
        if spec["case"] != "remesh" and status != "capacity":
            n, a, c, l = (data[k] for k in ("requests","attempts","conflicts","retry_limits"))
            require(n <= a <= 8*n and a == n+c-l and 8*l <= c and l <= n, "attempt accounting")
            require((status == "retry_limit") == (l > 0), "unreported retry limit")
    if method.startswith("ss-"):
        mode = data["version_mode"]
        if method == "ss-auto" and data["groups"] == 0:
            require(mode == "cell" and data["fallback"], "unexplained per-cell fallback")
        elif method == "ss-auto":
            require(mode == "auto" and 0 < data["groups"]*2 <= data["group_words"], "bad inference")
        elif method == "ss-cell":
            require(mode == "cell" and data["groups"] == 0, "cell mode mismatch")
        else:
            require(mode == "identity" or (mode == "cell" and data.get("identity") is True), "wrong identity control")
    require(isinstance(data["input_hash"], str) and len(data["input_hash"]) == 64, "input digest")
    require(seen.setdefault("input_hash", data["input_hash"]) == data["input_hash"], "input_hash changed")
    if spec["case"] == "remesh":
        from .remesh import INPUT_SHA, OUTPUT_SHA
        require(data["state_hash"] == OUTPUT_SHA and data["input_hash"] == INPUT_SHA and
                data["degenerate"] == 0 and data["faces"] > 0 and data["min_angle"] > 0,
                "upstream map changed")
        return
    if status not in COMPLETE and not (status == "retry_limit" and spec["case"] == "h1"):
        return
    if method in ("mod", "kasim"):
        require(integer(data["changes"]) and data["state_hash"], "missing external output")
        return
    require(data["process_ns"] > 0 and integer(data["init_ns"]), "invalid processing time")
    require(data["requests"] == data["changes"] + data["rejected"] + (data["retry_limits"] or 0),
            "unaccounted requests")
    for k in ("input_hash", "state_hash"):
        require(isinstance(data[k], str) and len(data[k]) >= 16, f"missing {k}")
    if spec["case"] == "h2":
        quality(data)
    if spec["case"] not in ("h1", "h2"):
        require(sum(data["outcomes"].values()) == data["committed"] == data["requests"] ==
                data["drawn"] == data["ordered_prefix"] == sum(data["worker_commits"]), "graph counts")
        require(len(data["worker_commits"]) == data["workers"], "worker count")
        if method != "seq":
            widths = data["width_histogram"]
            require(sum(widths.values()) == data["stages"] and
                    sum(int(w)*v for w,v in widths.items()) == data["requests"], "stage widths")
    elif sum(data["per_worker"]) != data["requests"]:
        raise ValueError("worker count")
    if external:
        seen = seen.setdefault(spec["seed"], {})
    exact = ["input_hash"]
    if spec["case"] not in ("h1", "h2"):
        exact += ["state_hash", "requests", "changes", "trace_hash"]
        require(bool(data["trace_hash"]), "missing graph trace")
        if spec["clock"] == "discrete":
            require(data["requests"] == 100*spec["size"], "wrong candidate count")
    elif spec["case"] == "h1":
        exact.append("requests")
        if status == "ok" and (spec["distribution"] == "disjoint" or spec["workers"] == 1):
            exact += ["state_hash", "changes"]
    for key in exact:
        require(seen.setdefault(key, data[key]) == data[key], f"{key} differs within pair")


def check_row(plan, number, row, seen):
    job = plan["jobs"][number]
    require(row["id"] == f'{plan["checksum"]}:{number}' and row["job"] == job,
            f"wrong order, duplicate or wrong plan at {number}")
    require(row["source"] == ["hpet", "hpet"], "clocksource changed")
    if row["status"] == "timeout":
        require(row["elapsed_s"] >= plan["limits"]["seconds"], "premature timeout")
        return
    if plan["stage"] == "memory":
        sample = row["group_rss"]
        require(integer(sample["samples"]) and set(sample["cpus"]) <= set(job["spec"]["cpus"]),
                "unexpected processor or sample count")
    stats = row["metrics"]
    require(stats["wall_ns"] == stats["end_raw_ns"]-stats["start_raw_ns"] > 0 and
            integer(stats["cpu_us"]) and stats["rss_kib"] > 0, "invalid timing")
    require(stats["codes"] == [0]*job["copies"], f"process failure {stats['codes']}")
    results = row["results"]
    require(len(results) == job["copies"], "missing trajectory")
    for spec, data in zip(commands(job), results, strict=True):
        check_result(spec, data, seen, plan["target"] == "external")
        if spec["method"] not in ("mod", "kasim"):
            require(data["diagnostic"] == (plan["stage"] == "diagnostic"), "diagnostic mix")
            if spec["case"] not in ("h1", "h2", "remesh"):
                require(data["verify"] == (plan["stage"] == "verify"), "verification mix")
    status = next((d["status"] for d in results if d["status"] != "ok"), "ok")
    require(status == row["status"], "exit reason mismatch")
    if plan["stage"] == "diagnostic" and status in (COMPLETE | {"retry_limit"}):
        require(len(results[0]["clocks"]) == job["spec"]["workers"], "missing TSC traces")


def read(root, partial=False):
    plan = manifest(root)
    rows = []
    seen = {}
    path = root / "runs.jsonl"
    segments = {}
    for file in (root/"checks").glob("segment-*.json"):
        segment = decode(file.read_text())
        stamp = file.name.removeprefix("segment-")
        for side in ("before-", "after-"):
            require((file.parent/(side+stamp)).is_file(), "segment without snapshot")
        start, end = segment["first"], segment["end"]
        require(segment["manifest"] == plan["checksum"] and 0 <= start <= end <= plan["count"],
                "segment does not belong to this plan")
        for boundary in (start, end):
            if boundary not in (0, plan["count"]):
                jobs = plan["jobs"]
                require(any(jobs[boundary-1][k] != jobs[boundary][k] for k in ("index","rep")),
                        "segment inside a comparison group")
        require(segments.setdefault(end, segment["prefix"]) == segment["prefix"], "conflicting segments")
    prefix = hashlib.sha256()
    if path.exists():
        with path.open("rb") as fp:
            for i, line in enumerate(fp):
                require(line.endswith(b"\n") and i < plan["count"], "truncated or extra row")
                prefix.update(line)
                if i+1 in segments:
                    require(prefix.hexdigest() == segments.pop(i+1), "changed measurement segment")
                row = unseal(decode(line))
                job = plan["jobs"][i]
                try:
                    check_row(plan, i, row, seen.setdefault((job["index"], job["rep"]), {}))
                except (ValueError, TypeError, KeyError) as e:
                    raise ValueError(f"row {i}: {e}") from e
                rows.append(row)
    require(not segments, "missing measurement segment")
    if not partial:
        require(len(rows) == plan["count"], f'missing runs: {len(rows)}/{plan["count"]}')
        final = unseal(decode((root / "checks/final.json").read_text()))
        require(final["manifest"] == plan["checksum"] and final["runs"] == file_hash(path),
                "wrong evidence binding")
        if plan["target"] == "external":
            meta = plan["metadata"]
            require(meta["eligibility"] == file_hash(root/"checks/eligibility.json")
                    and meta["replay"] == file_hash(root/"checks/replay.json"), "external evidence")
            replay = decode((root/"checks/replay.json").read_text())
            require(replay["binding"]["artifacts"]["eligibility.json"] == meta["eligibility"]
                    and replay["binding"]["graph_sha256"] == meta["binding"]["sha256"][str(BINS["graph"])]
                    and decode((root/"checks/eligibility.json").read_text())["eligible"] == plan["eligible"],
                    "participation mismatch")
        for name, sha in final["checks"].items():
            require(Path(name).name == name and sha == file_hash(root / "checks" / name),
                    "check evidence mismatch")
        environments(root/"checks", final["checks"], plan["metadata"]["environment"])
    return plan, rows
