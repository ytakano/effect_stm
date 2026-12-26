"""Verifiable, append-only segments of complete, paired local-search observations."""
import hashlib

from ..records import decode, digest, encode, file_hash, fixed, require, seal, unseal
from .check import check_prefix, check_row, same
from .matrix import LIMITS, TRIALS, block, make_plan


def projection(case, rows):
    # A censored run is not an estimate of the time needed to finish that input.
    groups = by_condition(rows)
    full = len(TRIALS["full"])
    seconds = 0
    size = 0
    for group in groups.values():
        complete = [r for r in group if r["status"] == "ok"]
        require(complete, "no completed pilot to project")
        seconds += (sum(r["metrics"]["wall_ns"] for r in complete)/len(complete))*full/1e9
        size += max(len(encode(seal(r)).encode())+1 for r in group)*full
    return dict(case=case, wall_seconds=seconds, pilot_incomplete=sum(r["status"] != "ok" for r in rows),
                peak_kib=max(r["metrics"]["rss_kib"] for r in rows), jsonl_bytes=size,
                max_seconds=max(r["metrics"]["wall_ns"] for r in rows)/1e9)


def previous(root, stage, binding, env):
    """Follow a chain of sealed predecessor stages for this case."""
    required = {"verify": "smoke", "pilot": "verify", "full": "pilot",
                "diagnostic": "pilot", "counts": "verify"}.get(stage)
    if not required:
        return None
    name = root.parent.name.removesuffix("-"+stage) + "-" + required
    prior = root.parent.parent/name/root.name
    plan, rows = read(prior)
    meta = plan["metadata"]
    require(plan["stage"] == required and meta["binding"] == binding and meta["environment"] == env,
            "incompatible prior build or host")
    require(all(r["status"] in {"ok", "retry_limit"} for r in rows), "prior stage failed")
    require(all(any(r["status"] == "ok" for r in group) for group in by_condition(rows).values()),
            "no successful prior run for one condition")
    result = dict(stage=required, final=file_hash(prior/"checks/final.json"))
    if required == "pilot":
        estimate = projection(root.name, rows)
        require(estimate["max_seconds"] < LIMITS["seconds"] and
                estimate["peak_kib"] < LIMITS["address_space_mib"]*1024, "pilot over budget")
        result["estimate"] = estimate
    return result


def by_condition(rows):
    groups = {}
    for row in rows:
        job = row["job"]
        spec = job["spec"]
        groups.setdefault((job["index"], spec["method"], spec["workers"]), []).append(row)
    return groups


def manifest(root):
    plan = decode((root/"manifest.json").read_text())
    body = unseal(plan)
    meta = plan["metadata"]
    unseal(meta["binding"]["audit"])
    require(root.name == plan["case"] and root.parent.name == meta["run"] and
            meta["run"].endswith("-"+plan["stage"]), "run name does not match manifest")
    same(body, make_plan(plan["case"], plan["stage"], meta), "unexpected experiment matrix")
    require(meta["environment"]["clocksource"] == "hpet" and meta["environment"]["ok"],
            "invalid planned host")
    same(meta["prior"], previous(root, plan["stage"], meta["binding"], meta["environment"]),
         "changed or missing predecessor")
    return plan


def files(checks):
    return {p.name: file_hash(p) for p in sorted(checks.iterdir()) if p.name != "final.json"}


def finish(plan, root):
    return dict(manifest=plan["checksum"], runs=file_hash(root/"runs.jsonl"), checks=files(root/"checks"))


def at_boundary(plan, n):
    return n == 0 or n == plan["count"] or block(plan["jobs"][n-1]) != block(plan["jobs"][n])


def segments(root, plan):
    """Only a closed segment can qualify for publication or resumption."""
    env = plan["metadata"]["environment"]
    end = 0
    with (root/"runs.jsonl").open("rb") as fp:
        for path in sorted((root/"checks").glob("segment-*.json")):
            rec = unseal(decode(path.read_text()))
            require(rec["manifest"] == plan["checksum"] and rec["first"] == end
                    and path.name == f"segment-{end:06}.json"
                    and end < rec["end"] <= plan["count"] and at_boundary(plan, rec["end"]),
                    "unpaired block or noncontiguous segments")
            require(fixed(rec["before"]) == env == fixed(rec["after"]), "host drift")
            sha = hashlib.sha256()
            for _ in range(end, rec["end"]):
                line = fp.readline()
                require(line.endswith(b"\n"), "missing or truncated observation")
                sha.update(line)
            require(sha.hexdigest() == rec["rows"], "modified rows in closed segment")
            end = rec["end"]
        return end, fp.tell()


def check_reference(root, plan):
    path = root/"checks/reference.json"
    require(file_hash(path) == plan["metadata"]["reference"], "changed reference cases")
    refs = unseal(decode(path.read_text()))
    expected = {refkey(job) for job in plan["jobs"]}
    require(set(refs["cases"]) == expected and refs["jobs"] == digest(plan["jobs"]), "wrong reference set")
    return refs["cases"]


def refkey(job):
    return "%d-%d" % block(job)


def clock_input(rows):
    for row in rows:
        if row["status"] == "timeout":
            continue
        data = row["data"]
        yield row["id"], dict(cpus=data["cpus"], clocks=data["clocks"])


def check_clocks(root, rows):
    observed = unseal(decode((root/"checks/clocks.json").read_text()))
    require(set(observed["evidence"]) == {key for key, _ in clock_input(rows)}, "missing clock trace")
    for row in rows:
        if row["status"] == "timeout":
            continue
        d = row["data"]
        verdict = observed["evidence"][row["id"]]
        if d["clock_ok"]:
            same(verdict, {"samples": d["requests"]}, "bad persisted clock verdict")
        else:
            require(bool(verdict.get("error")), "invalid clock was accepted")


def read(root, partial=False):
    plan = manifest(root)
    checks = root/"checks"
    if not partial:
        same(unseal(decode((checks/"final.json").read_text())), finish(plan, root), "changed archive")
        require(not (checks/"pending.json").exists(), "open segment")
    refs = check_reference(root, plan)
    end, offset = segments(root, plan)
    require(partial or end == plan["count"], "incomplete measurement")
    require(offset == (root/"runs.jsonl").stat().st_size, "unqualified or extra rows")
    observed, rows = {}, []
    previous_end = 0
    with (root/"runs.jsonl").open("rb") as fh:
        for i, line in enumerate(fh):
            record = decode(line)
            require(encode(record).encode()+b"\n" == line, "noncanonical row")
            row = unseal(record)
            check_row(plan, i, row, observed)
            if row["status"] != "timeout":
                m = row["metrics"]
                require(previous_end < m["start_raw_ns"], "overlapping or reordered jobs")
                previous_end = m["end_raw_ns"]
                check_prefix(row, refs[refkey(row["job"])])
            rows.append(row)
    if not partial and plan["stage"] == "diagnostic":
        check_clocks(root, rows)
    return plan, rows
