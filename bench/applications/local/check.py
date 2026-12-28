"""Check the job identity, accounting, quality, clock and version evidence."""
import re

from ..records import digest, integer, require
from .matrix import HASHES, INVARIANTS, SS_VARIANTS, STM, block
from .routing_oracle import distances


def same(actual, expected, reason):
    # Reject bool masquerading as 0 or 1 and float masquerading as int.
    require(digest(actual) == digest(expected), reason)


def select(row, keys):
    return {k: row[k] for k in keys}


SCAN_KINDS = ("slot", "group", "pending", "link", "revalidate", "finalize")
SCAN_FIELDS = {"rereads", *(kind+"_"+field for kind in SCAN_KINDS for field in ("calls", "entries")),
               *(kind+"_"+field for kind in ("slot", "group")
                 for field in ("hits", "first", "collisions", "filtered", "hints"))}


def check_scans(data, grouped, reread, index):
    cs = data["counters"]
    scans = cs["scans"]
    require(isinstance(scans, dict) and scans.keys() == SCAN_FIELDS
            and all(integer(v) for v in scans.values()), "missing or invalid scan counts")
    require(sum(scans[k+"_entries"] for k in SCAN_KINDS) == cs["scanned_entries"],
            "scan totals differ")
    require(scans["revalidate_calls"] + scans["finalize_calls"] == cs["validations"],
            "validation totals differ")
    for kind in ("slot", "group"):
        hits, first, collisions, filtered, hints, calls, entries = (
            scans[kind+"_"+k] for k in ("hits", "first", "collisions", "filtered", "hints", "calls", "entries"))
        require(hits+first == calls and collisions+filtered <= first and hints <= hits
                and hits+collisions <= entries <= calls*(data["read_bound"]+1),
                "bad "+kind+" lookup accounting")
        if index in (kind, "both", "hints"):
            require(collisions+filtered == first, "missing indexed negatives")
        else:
            require(filtered == 0, "unexpected indexed negative")
        if index != "hints":
            require(hints == 0, "unexpected position hint")
    if data["status"] != "ok":
        return
    n, changed, width = data["requests"], data["changes"], data["width"]
    if data["case"] == "radio":
        shared = (1+width*data["choices"])*n
        slots = groups = (1+width)*n
        pending = shared*3+changed
        links = changed if grouped else n
        passes = slots if grouped or reread else shared
        expected_entries = (width+1)*(width*n//2 + passes-slots)
        require(scans["revalidate_entries"] == expected_entries
                and scans["finalize_entries"] == (width+1)*changed, "radio validation scans")
    else:
        h = width+1
        oracle = distances(width, data["shape"], data["rounds"], data["initial_seed"], data["seed"])
        require(oracle.trace == data["trace_hash"], "routing decisions differ from distance oracle")
        shared = 10*h*n
        slots = (6*h+4)*n+oracle.distinct
        base = (2 if data["method"] == "ss-auto" else 6)*h+4
        groups = base*n+oracle.distinct
        require(scans["finalize_entries"] == base*changed+oracle.accepted, "routing final scans")
        if grouped or reread:
            # Sum (base+D)*(base+D-1)/2 over all proposals.
            entries = n*base*(base-1)//2 + base*oracle.distinct + oracle.triangles
            require(scans["revalidate_entries"] == entries, "routing validation scans")
        pending = (20+18*h)*n
        links = cs["cas_attempts"] if grouped else 10*n
        passes = groups if grouped or reread else shared
    expected = dict(slot_calls=shared, slot_first=slots, group_calls=shared if grouped else 0,
                    group_first=groups if grouped else 0, pending_calls=pending, link_calls=links,
                    revalidate_calls=passes, finalize_calls=changed,
                    rereads=shared-slots if reread and not grouped else 0)
    same(select(scans, expected), expected, "unexpected SS reads, writes or validation passes")


def check_backend(spec, data, count, expected_variant):
    method = spec["method"]
    radio = spec["case"] == "radio"
    grouped = method == "ss-auto" and not radio
    identity = method == "ss-identity"
    width, channels = spec["width"], spec["choices"]
    variant = data.get("ss_variant")
    if expected_variant is not None:
        require(variant == expected_variant, "wrong SS build")
    if "ss_variant" in data:
        require(isinstance(variant, str) and variant in SS_VARIANTS, "unknown SS variant")
        reread, index = SS_VARIANTS[variant]
        if radio or not (grouped or identity):
            index = "none"
        require(data.get("ss_index_effective") == index, "wrong effective SS index")
    else:
        require("ss_index_effective" not in data, "missing SS build")
    mode, backend = "NA", method
    if method.startswith("ss-"):
        backend = "ss-stm-grouped-64" if grouped or identity else "ss-stm-64"
        mode = "auto" if grouped else "cell"
    if method == "tl2":
        backend = "tl2-bounded-64"
    if count and method in STM:
        backend += "-diagnostic"
    expected = dict(backend_id=backend, version_mode=mode, identity=identity,
                    groups=67072 if grouped else 0, group_words=200704 if grouped else 0,
                    fallback="no_shared_groups" if radio and method == "ss-auto" else None)
    if method in STM:
        if radio:
            expected.update(k=315426, generated_read_bound=8192, generated_write_bound=4098,
                            read_bound=129, write_bound=1, read_calls=2+2*width*channels,
                            read_words=width+1, write_words=1)
        else:
            expected.update(k=14755, generated_read_bound=1816, generated_write_bound=526,
                            read_bound=1038, write_bound=10, read_calls=10+14*(width+1),
                            read_words=8*(width+1)+6, write_words=10)
        require(all(integer(data[k]) and data[k] > 0 for k in ("store_bytes", "context_bytes")),
                "missing STM footprint")
    elif method in ("direct", "scan"):
        expected.update(context_bytes=0, store_bytes=32768 if radio else 512*(12*width+8)+256**2*4)
        if radio:
            expected.update(read_calls=1+width*(channels if method == "scan" else 1),
                            read_words=width+1, write_words=1)
    same(select(data, expected), expected, "wrong backend, groups, footprint or bounds")
    require(("counters" in data) == count, "wrong counter binary")
    if count:
        cs = data["counters"]
        require(all(integer(cs[k]) for k in ("requests", "cas_attempts", "validations", "scanned_entries")),
                "bad counters")
        expected = data["requests"] if method in STM else 0
        require(cs["requests"] == expected, "wrong number of counter records")
        detailed = variant is not None and method.startswith("ss-")
        require(("scans" in cs) == detailed, "wrong diagnostic scan format")
        if detailed:
            check_scans(data, grouped or identity, reread, index)
        if data["status"] == "ok" and method in STM:
            writes = 1 if radio else (4 if grouped else 10)
            require(cs["cas_attempts"] == data["changes"]*(writes+int(method == "tl2")), "bad CAS count")
            require(cs["scanned_entries"] > 0, "missing scan counts")
            if method == "tl2":
                require(cs["validations"] == data["changes"], "bad TL2 validation count")
            elif detailed:
                # Both CAS and the separate read/commit validation counts have been checked.
                return
            elif radio:
                reads = 1+width*(1 if identity else channels)
                require(cs["validations"] == reads*expected+data["changes"], "bad radio validations")
            elif method == "ss-cell":
                require(cs["validations"] == 10*(width+1)*expected + data["changes"],
                        "bad per-cell validations")
            else:
                distinct = arcs(data)
                require(expected <= distinct <= 2*(width+1)*expected, "bad distinct distance count")


def arcs(data):
    """Infer the total number of distinct distance words per proposal from the group counts."""
    factor = {"ss-auto": 2, "ss-identity": 6}[data["method"]]
    base = (factor*(data["width"]+1)+4)*data["requests"] + data["changes"]
    return data["counters"]["validations"]-base


def quantiles(ns):
    values = sorted(ns)
    n = len(values)
    return dict(count=n, **{f"p{p}": values[(n*p+99)//100-1] if n else None for p in (50, 99)})


def check_diagnostic(data):
    fields = {"latency_ns", "successful_latency_ns", "clock_ok", "clock_checks",
              "worker_latency_ns", "clocks", "clock_failure"}
    if not data["diagnostic"]:
        require(not fields.intersection(data), "unexpected clock fields")
        return
    success, failed = [], []
    for cpu, jobs, samples, clock, ok in zip(data["cpus"], data["worker_jobs"],
                                            data["worker_latency_ns"], data["clocks"],
                                            data["clock_checks"], strict=True):
        require(type(ok) is bool and jobs == len(samples) == clock["samples"], "bad sample count")
        if ok:
            require(clock["calibration"]["cpu"] == cpu, "clock CPU mismatch")
        for x in samples:
            require(type(x) is int, "non-integer latency")
            if x < 0:
                failed.append(-1-x)
            else:
                success.append(x)
    require(len(success) == data["committed"] and len(failed) == data["requests"]-len(success),
            "incorrect failed sample count")
    if data["clock_ok"] is True:
        require(all(data["clock_checks"]) and data["status"] != "clock_error"
                and "clock_failure" not in data, "bad clock status")
        same(data["latency_ns"], quantiles(success+failed), "bad latency quantile")
        same(data["successful_latency_ns"], quantiles(success), "bad successful quantile")
    else:
        require(data["clock_ok"] is False and data["status"] != "ok" and data["clock_failure"]
                and "latency_ns" not in data and "successful_latency_ns" not in data,
                "invalid clock result accepted")


def check_result(spec, data, count=False, expected_variant=None):
    same(select(data, spec), spec, "wrong measured input, method, seeds or placement")
    status = data["status"]
    require(status in {"ok", "capacity", "retry_limit", "clock_error"}
            and data["invariants"] is True, "invalid measurement")
    require((status == "ok") == ("failure" not in data), "missing or unexpected failure record")
    require(all(re.fullmatch("[0-9a-f]{64}", data[k]) for k in HASHES), "bad SHA-256")
    integers = ("init_ns", "process_ns", "post_ns", "generation_ns", "kernel_ns", "initial_cost", "final_cost",
                "gain", "changes", "rejected", "requests", "committed", "attempts", "conflicts",
                "retry_limits", "capacity_failures", "batches")
    require(all(integer(data[k]) for k in integers) and data["init_ns"] and data["post_ns"]
            and data["kernel_ns"] > 0 and data["process_ns"] >= data["generation_ns"]+data["kernel_ns"], "bad times or counts")
    per_round, size = (4, 2048) if spec["case"] == "radio" else (1, 256)
    n = spec["workers"]
    b = data["batches"]
    require(0 < b <= per_round*spec["rounds"] and data["requests"] == b*size, "wrong batch size")
    same(data["worker_jobs"], [b*(size*(i+1)//n-size*i//n) for i in range(n)], "bad worker split")
    req, done = data["requests"], data["committed"]
    limits, capacity = data["retry_limits"], data["capacity_failures"]
    require(req == done+limits+capacity and done == data["changes"]+data["rejected"], "response counts")
    require(data["attempts"] == req + data["conflicts"] - limits
            and 8*limits <= data["conflicts"] and data["attempts"] <= req*8, "attempt accounting")
    if spec["method"] != "tl2" or n == 1:
        require(data["conflicts"] == 0, "unexpected conflict in independent jobs")
    if req != done:
        reason = data["failure"]
        require(spec["method"] in STM and req-done <= size
                and integer(reason["job"]) and req-size <= reason["job"] < req
                and integer(reason["attempts"]) and 1 <= reason["attempts"] <= 8, "invalid failed job")
        if capacity:
            require(reason["error"] in ("Full", "PoolExhausted", "Stm(ReadFull)", "Stm(WriteFull)"),
                    "wrong capacity failure")
        else:
            require(reason["attempts"] == 8 and reason["error"] == "RetryLimit { last: ClockReservation }",
                    "unexpected conflict on disjoint proposals")
    if capacity:
        require(status == "capacity", "capacity status")
    elif limits:
        require(status == "retry_limit", "retry status")
    else:
        require(status in ("ok", "clock_error") and b == per_round*spec["rounds"], "partial job")
    costs = data["costs"]
    require(len(costs) == 1+(b-int(req != done))//per_round and costs[0] == data["initial_cost"]
            and all(integer(c) for c in costs) and all(a >= z for a, z in zip(costs, costs[1:]))
            and costs[-1] >= data["final_cost"] and (req != done or costs[-1] == data["final_cost"])
            and data["initial_cost"] == data["final_cost"] + data["gain"]
            and data["gain"] >= data["changes"] and bool(data["gain"]) == bool(data["changes"]),
            "objective mismatch")
    require(status != "clock_error" or spec["diagnostic"], "unexpected clock failure")
    check_backend(spec, data, count, expected_variant)
    check_diagnostic(data)


def check_interval(d, metrics):
    for clock, samples in zip(d["clocks"], d["worker_latency_ns"], strict=True):
        checks = clock["trace"]["inspections"]
        start, end = (checks[i]["sample"]["raw"] for i in (0, -1))
        require(metrics["start_raw_ns"] <= start < end <= metrics["end_raw_ns"],
                "foreign clock trace")
        elapsed = sum(x if x >= 0 else -1-x for x in samples)
        # Allow calibration uncertainty, two bracket widths and per-request rounding.
        require(0 < elapsed <= (end-start)*1.0002 + 21_000 + len(samples), "invalid latency sum")


def check_prefix(row, ref):
    d = row["data"]
    fields = ("input_hash", "jobs_hash", "initial_cost")
    same(select(d, fields), select(ref, fields), "wrong input, schedule or starting cost")
    same(d["costs"], ref["costs"][:len(d["costs"])], "wrong completed round costs")
    if d["requests"] == d["committed"]:
        same(select(d, INVARIANTS), ref, "serial reference mismatch")


def check_row(plan, index, row, paired, expected_variant=None):
    job = plan["jobs"][index]
    require(row["id"] == f'{plan["checksum"]}:{index}' and row["source"] == ["hpet", "hpet"],
            "wrong run id or clock source")
    same(row["job"], job, "unexpected, missing, duplicate or reordered job")
    if row["status"] == "timeout":
        require(row["elapsed_s"] >= plan["limits"]["seconds"]
                and "data" not in row and "metrics" not in row, "invalid timeout")
        return
    require(row["status"] != "invalid", "child process error")
    m, d = row["metrics"], row["data"]
    require(m["codes"] == [0] and not row.get("stderr") and row["status"] == d["status"],
            "invalid supervisor status")
    require(all(integer(m[k]) and m[k] > 0 for k in ("wall_ns", "cpu_us", "rss_kib", "start_raw_ns",
                                                     "end_raw_ns"))
            and m["wall_ns"] == m["end_raw_ns"]-m["start_raw_ns"] and
            1.001*m["wall_ns"] >= d["process_ns"]+d["init_ns"]+d["post_ns"], "bad resource readings")
    planned = plan.get("metadata", {}).get("ss_variant")
    if planned is not None:
        require(expected_variant is None or expected_variant == planned, "SS build conflicts with plan")
        expected_variant = planned
    check_result(job["spec"], d, plan["stage"] == "counts", expected_variant)
    if d.get("clock_ok"):
        check_interval(d, m)
    if d["committed"] == d["requests"]:
        evidence = select(d, INVARIANTS)
        same(paired.setdefault(block(job), evidence), evidence, "input, decisions, objective or final state differ")
        if plan["stage"] == "counts" and d["case"] == "routing" and d["method"] in ("ss-auto", "ss-identity"):
            key = (*block(job), "distance words")
            require(paired.setdefault(key, arcs(d)) == arcs(d), "distance count mismatch between grouped engines")
