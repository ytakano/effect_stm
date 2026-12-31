"""Validate the work, map and diagnostic totals of the K-means comparison."""
import math

from . import stats
from .stats import require

# Independent sequential calculation for the first 512 points and MT19937 seed 7.
INPUT = "5ab11091dc19d45cc74b2d2977d07b5ae79117d0ef8083375d7338d7da171a36"
COUNTS = [59, 18, 80, 31, 30, 68, 34, 12, 10, 39, 20, 36, 22, 34, 19]
CHANGES = [512, 14, 1, 1, 0]
GROUPS = {"off": (0, 0), "legacy": (120, 480), "rlar": (60, 480), "new": (15, 495)}

# Full-input solution checked by the sequential port and by the previous paper run.
FULL_INPUT = "c8853f47d9dac7187b9ada0213447813c15eec2ada2ef8cbfac845faf41a49d2"
FULL_COUNTS = [8156, 4162, 1419, 4092, 8220, 1407, 4067, 4103, 1323, 3992, 4039, 8107, 4134, 4155, 4160]
FULL_CHANGES = [
    65536, 11564, 395, 294, 240, 200, 164, 130, 105, 96, 80, 73, 48, 46, 38, 34, 26,
    18, 15, 11, 11, 21, 21, 34, 33, 26, 14, 13, 15, 16, 12, 12, 16, 12, 10, 10, 10,
    10, 5, 7, 9, 7, 7, 9, 9, 12, 13, 9, 5, 7, 6, 4, 5, 3, 4, 2, 1, 2, 4, 3, 1, 0,
]
REASONS = ("conflict_begin", "conflict_read", "conflict_validation",
           "conflict_write", "conflict_clock")
VARIANTS = {"ss-all": "off", "tl2-both": "off", "ss": "new", "tl2": "new",
            "single": "new", "multi": "new", "ss-rlar": "rlar", "tl2-rlar": "rlar",
            "ss-legacy": "legacy", "tl2-legacy": "legacy"}


def comparison_item(spec):
    engine = spec["engine"]
    return dict(backend="tl2" if engine.startswith("tl2") else "ss",
                workers=spec["workers"], variant=VARIANTS[engine])


def check(row, counts):
    """Extra requirements of the full-input series, including its short audits."""
    spec, layout = row["case"], row["layout"]
    p, engine = spec["workers"], spec["engine"]
    digest, changes, clusters, sse = (
        (INPUT, CHANGES, COUNTS, 3246.3984292006853) if spec["smoke"] else
        (FULL_INPUT, FULL_CHANGES, FULL_COUNTS, 304321.71960574697))
    require(spec["app"] == "kmeans" and row["input_sha256"] == digest, "K-means input mismatch")
    require(layout["cells"] == 66033 and layout["reads"] == layout["writes"] == 34,
            "K-means layout")
    require(p != 1 or counts["conflicts"] == 0, "unexpected uncontended conflict")
    if engine in VARIANTS:
        v = row["versions"]
        variant = VARIANTS[engine]
        require((v["groups"], v["covered"]) == GROUPS[variant]
                and (v["inferred_groups"], v["inferred_cells"]) ==
                GROUPS["new" if variant == "off" else variant], "unexpected VG map")
        if variant != "off":
            marker = {"new": "", "rlar": "Rlar", "legacy": "Legacy"}[variant]
            require(f"::kmeans::tx::__{marker}VersionGroups," in layout["backend"],
                    "wrong K-means map type")
        if engine not in ("single", "multi"):
            require(layout["context_bytes"] > 0 and not layout["coordinator_bytes"]
                    and not layout["issuer_bytes"], "unexpected delegation")
    if row["diagnostic_build"]:
        require(engine in VARIANTS and engine not in ("single", "multi") and spec["mode"] == "task",
                "unexpected diagnostic configuration")
        for w, d in zip(row["workers"], row["diagnostics"], strict=True):
            require(all(type(d.get(r)) is int and 0 <= d[r] < 2**64 for r in REASONS)
                    and sum(d[r] for r in REASONS) == w["conflicts"]
                    and d["conflict_begin"] == 0
                    and all(w[r.replace("conflict_", "limit_")] <= d[r] for r in REASONS),
                    "missing or inconsistent conflict reasons")
            if engine.startswith("tl2"):
                # Every successful clock reservation starts a validation pass.
                require(d["clock_cas_attempts"] == d["validations"] + d["conflict_clock"],
                        "TL2 clock conflict count")
            else:
                require(d["conflict_clock"] == 0, "clock conflict on SS-STM")
    if row["work_status"] != "complete":
        return
    d = row["details"]
    n, iterations = changes[0], len(changes)
    require(d["points"] == n and d["clusters"] == 15 and d["counts"] == clusters
            and d["iterations"] == iterations and d["changes"] == changes
            and d["units"] == d["success"] == n*iterations
            and math.isclose(d["sse"], sse, rel_tol=1e-14), "K-means result")
    # A non-final three-point chunk issues one claim. Each worker publishes,
    # reads the change count, then reads four aggregates per cluster.
    expected = (n + (n-1)//3 + 62*p)*iterations + 16*(iterations-1)
    require(counts["requests"] == counts["completed"] == expected, "K-means requests")
    if row["diagnostic_build"]:
        data = diagnostic(comparison_item(spec), row, counts)
        if engine.startswith("tl2"):
            updates = expected - 61*p*iterations
            require(data["validations"] == updates + data["conflict_validation"],
                    "TL2 validation conflict count")


def diagnostic(item, row, counts):
    data = stats.diagnostics(row)
    n, iterations = (row["details"][k] for k in ("points", "iterations"))
    claims = (n-1)//3
    ss = item["backend"] == "ss"
    p = item["workers"]
    for w in row["diagnostics"]:
        require("rechecked_versions" in w and "validations" in w and "cas_attempts" in w
                and "clock_cas_attempts" in w and "read_registrations" in w
                and "unlogged_reads" in w, "missing VG diagnostic")
        require(w["rechecked_versions"] <= w["scans"], "rechecks exceed scans")
        require(0 <= w["clock_cas_attempts"] <= w["cas_attempts"]
                and (w["clock_cas_attempts"] == 0 if ss else
                     w["validations"] <= w["clock_cas_attempts"] <= w["attempts"]),
                "clock CAS accounting")
    locks = data["cas_attempts"] - data["clock_cas_attempts"]
    # A contribution changes membership plus all the heads cleared for one
    # cluster. Each claim/publish takes one lock, and advance takes two.
    heads = {"off": 33, "legacy": 9, "rlar": 5, "new": 1}[item["variant"]]
    required = (n*(1+heads) + claims + p)*iterations
    required += (15*heads + 2)*(iterations-1)
    updates = counts["completed"] - 61*p*iterations
    extra = 34*counts["conflicts"]
    require(required <= locks <= required + (1+heads)*counts["conflicts"], "lock CAS accounting")
    require(data["validations"] >= updates and (ss or data["clock_cas_attempts"]
            <= updates + counts["conflicts"]), "update validations or TL2 reservations")
    # Contributions, claims and publishes always register their distinct
    # reads. Each worker also reads delta and 60 nine-word aggregates.
    logged = (n*34 + claims + p)*iterations
    expected = logged + 541*p*iterations
    observed = data["read_registrations"] + data["unlogged_reads"]
    require(logged <= data["read_registrations"] and expected <= observed <= expected + extra
            and (not ss or not data["unlogged_reads"]), "logical read accounting")
    # No transaction starts with two directly addressable reads. SS checks
    # each prior head once per new head. All reads of an update are covered
    # by its locks. TL2 validates each logged read even for grouped locks.
    if ss:
        aggregate = {"off": 9, "legacy": 3, "rlar": 2, "new": 1}[item["variant"]]
        cost = math.comb(heads+1, 2)
        rechecks = (n*cost + 60*p*math.comb(aggregate, 2))*iterations
        extra = max(cost, math.comb(aggregate, 2))*counts["conflicts"]
    else:
        rechecks = logged
    require(data["prefetches"] == 0 and data["scans"] > 0
            and rechecks <= data["rechecked_versions"] <= rechecks + extra,
            "revalidation accounting")
    data.update(requests=counts["requests"], conflicts=counts["conflicts"], lock_cas_attempts=locks)
    for key in ("cas_attempts", "clock_cas_attempts", "lock_cas_attempts", "validations"):
        data[key+"_per_attempt"] = data[key]/data["attempts"]
    return data
