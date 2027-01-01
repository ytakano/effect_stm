"""Validate individual rounds independently of schedule and plot generation."""
import re
from collections import Counter

from . import kmeans_checks
from .schedule import SCALING_FIGURES, check_series
from .stats import histogram, require

# The full-size input fingerprints in paper/ja/data/study/decision.json.
SCALING_INPUTS = {
    "bayes": "c6030a2f9ff207f073ff3a1abeb6ac13b47f442e4a29b639023280b1520ecf86",
    "genome": "92f53e35216b1ce68700965c4ccd3923410ff78b864c40ec8c003650aa6dda45",
    "intruder": "fb0d3f26a4b58da04caa7d511251f0fc0f9bdbadcdd3cab5297a748e74dd3ad2",
    "kmeans": kmeans_checks.FULL_INPUT,
    "labyrinth": "95b975b90ff7790bcfa46c38c6cd0bf5380407451a385016837ffbf842f1c3e7",
    "ssca2": "6be86e77b20097debd3dadccb64cc90e167ba1910c977e3fbba8889f94fbfe7e",
    "vacation": "9e359ce1b8e328c6441f61a2d411c1e8aa59353cdcac1c4a8ed2ae55b484d58c",
    "yada": "e496cf5eabe9ec0f8845b39fc1a56e6013961eec706bbb7056dcbf79468ad560",
}

BACKENDS = {"gl": "global-try", "mutex": "mutex", "2plsf": "2plsf-bounded-64",
            "mv": "multiverse-bounded-64", "dctl": "dctl-bounded-64",
            "dcotl": "dcotl-bounded-64", "norec": "norec-bounded-64"}
BASE_COUNTS = set(("requests completed calls attempts conflicts hit_limit limits resubmitted "
                  "exhausted active eligible leaders members entered exited alternate_cas alternate_join "
                  "batches followers waits wait_ns").split())
LIMIT_REASONS = ("limit_begin", "limit_read", "limit_validation", "limit_write", "limit_clock")
COUNT_KEYS = BASE_COUNTS | set(LIMIT_REASONS) | {"max_calls"}


def features(engine):
    if engine in BACKENDS:
        return False, False, False
    tag = engine.split("-")[-1]
    all_ss = tag in ("ss", "all", "single", "multi")
    both = all_ss or tag in ("tl2", "both")
    return all_ss or tag == "pf", both or tag == "ro", both or tag == "rw"


def full_size(app, d):
    """Check the selected input size again, independently of the smoke flag."""
    units = d["units"]
    if app == "bayes":
        return d["records"] == 4096 and units == d["iterations"]*32
    if app == "genome":
        return units == 16777216 and d["reconstructed_bases"] == 16384 and d["exact"]
    if app == "intruder":
        return units == d["success"] == 262144
    if app == "kmeans":
        return (d["points"] == sum(d["counts"]) == 65536 and d["clusters"] == 15
                and d["changes"][-1] == 0 and units == d["points"]*d["iterations"])
    if app == "labyrinth":
        return units == d["success"]+d["no_route"] == 512
    if app == "ssca2":
        return d["vertices"] == 1048576 and units == 22934058
    if app == "vacation":
        return units == 4194304 and d["remaining_bookings"]+d["canceled"] == d["booked"]
    if app == "yada":
        return d["initial_elements"] == 1999998 and d["bad"] == 0 and d["min_angle"] >= 15-1e-9
    return False


def labyrinth_requests(details, workers, smoke, requests, reads):
    """Reconstruct the fixed request counts and bound the variable path transfers."""
    jobs, copies = (96, 12) if smoke else (512, 7168)
    n = details["searches"]
    largest = details["max_candidate_runs"]
    retries = details["reroutes"]
    require(all(type(details[k]) is int and details[k] >= 0 for k in
                ("units", "searches", "reroutes", "success", "no_route", "max_candidate_runs"))
            and details["units"] == details["success"] + details["no_route"] == jobs
            and jobs <= n == jobs + retries <= jobs**2 and largest <= 1024
            and workers >= 1 and retries <= details["success"]*(workers-1),
            "invalid Labyrinth work")
    # Each worker also observes the empty queue once and publishes once.
    known = dict(pop=jobs+workers, copy_grid=n*copies, reserve=n-details["no_route"],
                 publish=workers)
    blocks = requests - sum(known.values())
    most = (largest + 3)//4
    # A rejection needs both a nonempty candidate and a newly occupied cell.
    # A winning path can invalidate at most one search per other worker.
    winners = (retries+workers-2)//(workers-1) if retries else 0
    minimum = most + max(0, retries + winners - 1)
    require(minimum <= blocks <= known["reserve"]*most, "invalid Labyrinth transfers")
    if "request_counts" not in details and reads == 4096:
        # Archived two-pass binaries predate the private candidate buffer.
        return
    reported = details.get("request_counts")
    require(isinstance(reported, dict) and all(type(x) is int for x in reported.values())
            and reported == dict(known, stage=blocks), "incorrect Labyrinth request counts")


def configuration(row, engine, diagnostic):
    layout = row["layout"]
    require(row["diagnostic_build"] is diagnostic, "wrong binary type")
    require(tuple(layout[k] for k in ("pf", "ro", "rw")) == features(engine),
            f"specialization mismatch in {engine}")
    require(layout["cells"] > 0 and layout["store_bytes"] >= 4 * layout["cells"]
            and layout["reads"] >= 0 and layout["writes"] > 0, "bad layout")
    if engine in BACKENDS:
        require(layout["id"] == BACKENDS[engine] and "versions" not in row, "wrong backend")
        return
    v = row["versions"]
    vg = engine in ("ss", "tl2", "single", "multi")
    require(v["requested"] is vg and v["covered"] == (v["inferred_cells"] if vg else 0)
            and v["groups"] == (v["inferred_groups"] if vg else 0), "incorrect VG map")
    require(0 <= 2 * v["inferred_groups"] <= v["inferred_cells"] <= layout["cells"]
            and (v["inferred_groups"] == 0) == (v["inferred_cells"] == 0)
            and v["reserved_bytes"] == 8 * layout["cells"]
            and v["active_bytes"] == 8 * (layout["cells"] - v["covered"] + v["groups"]),
            "VG footprint mismatch")
    tl = engine.startswith("tl2")
    if v["groups"]:
        name = "tl2-grouped" if tl else "ss-stm-grouped"
    else:
        name = "tl2-bounded" if tl else "ss-stm"
    expected = name + "-64" + ("-diagnostic" if diagnostic else "")
    require(layout["id"] == expected, f"expected {expected}, got {layout['id']}")


def validate(row, spec, diagnostic=False, *, initial_series=False, kmeans=False, scaling=False):
    require(row["case"] == spec, "different request")
    engine = spec["engine"]
    if scaling:
        check_series(diagnostic, kmeans=kmeans, scaling=scaling)
        require(not initial_series and spec["mode"] == "task" and spec["app"] in SCALING_INPUTS
                and (engine, spec["workers"]) in SCALING_FIGURES[2], "invalid scaling case")
        require(spec["smoke"] or row["input_sha256"] == SCALING_INPUTS[spec["app"]],
                "scaling input mismatch")
    # All grouped maps for one STM must have identical specialization flags.
    base = engine
    if kmeans and kmeans_checks.VARIANTS.get(engine) in ("legacy", "rlar"):
        base = engine.split("-")[0]
    configuration(row, base, diagnostic)
    require(re.fullmatch("[0-9a-f]{64}", row["input_sha256"]), "input hash")
    status = row["status"]
    require(status in ("complete", "exhausted", "timeout", "environment"), "run status")
    require(row["work_status"] in ("complete", "exhausted", "timeout")
            and (status == "environment" or row["work_status"] == status), "work status")
    tx = spec["mode"] == "tx"
    require(len(row["workers"]) == spec["workers"], "worker count")
    if not spec["smoke"] or spec["audit"]:
        require(row["resident_vm_bytes"] > 0, "missing residency evidence")
    if not spec["smoke"] or row["traces"]:
        require(len(row["traces"]) == 1 + (spec["workers"] if tx else 0), "CPU traces")
        require(isinstance(row["control_ticks"], list) and len(row["control_ticks"]) == 2,
                "missing controller clock")
    require((status == "environment") == bool(row["clock_error"]), "clock classification")
    require(status == "environment" or row["elapsed_ns"] > 0, "elapsed time")
    require(status == "environment" or
            (status == "timeout") == (row["elapsed_ns"] >= spec["timeout"]*10**9),
            "timeout classification")
    counts = Counter()
    fields = BASE_COUNTS if initial_series else COUNT_KEYS
    for w in row["workers"]:
        require(w.keys() == fields and all(type(x) is int and 0 <= x < 2**64
                                              for x in w.values()), "invalid counters")
        n, c = w["requests"], w["calls"]
        require(n == w["completed"] + w["exhausted"] and n <= 2**32, "missing completion")
        if engine == "mutex":
            require(not any(v for k, v in w.items() if k not in ("requests", "completed")),
                    "STM counters on Mutex")
        else:
            h, e, limits = w["hit_limit"], w["exhausted"], w["limits"]
            require(n <= c <= n * 1024 and c == n + w["resubmitted"] and e <= 1
                    and h + 1023*e <= limits <= 1023*h + e
                    and w["exhausted"] <= w["hit_limit"] <= min(w["limits"], n)
                    and w["limits"] == w["resubmitted"] + w["exhausted"]
                    and c + 1023 * w["limits"] <= w["attempts"] <= 1024 * c
                    and w["attempts"] == w["conflicts"] + w["completed"], "attempt budget")
            if not initial_series:
                maximum = w["max_calls"]
                require(sum(w[reason] for reason in LIMIT_REASONS) == limits, "limit reasons")
                if not h:
                    require(maximum == int(n > 0), "unexpected repeated call")
                elif e:
                    require(maximum == 1024, "missing exhausted call")
                else:
                    require(2 <= maximum <= 1024 and maximum-1+h-1 <= limits <= h*(maximum-1),
                            "invalid maximum calls per request")
        require(w["members"] + w["leaders"] <= w["eligible"] <= w["active"] <= c
                and w["leaders"] <= w["batches"] <= 3 * w["leaders"]
                and w["batches"] <= w["followers"] <= 6 * w["batches"]
                and w["exited"] <= w["entered"] <= w["exited"]+1
                and w["alternate_join"] <= min(w["members"], w["alternate_cas"])
                and w["alternate_cas"] <= w["eligible"], "delegation accounting")
        require(w["waits"] == (w["members"] if tx else 0)
                and (w["waits"] or w["wait_ns"] == 0), "reply timing")
        require(engine in ("single", "multi") or w["active"] == w["entered"] == 0,
                "unexpected participation")
        require(engine == "multi" or w["alternate_cas"] == 0, "unexpected extra key")
        counts.update(w)
    require(counts["members"] == counts["followers"], "unmatched handoff")
    require(status not in ("complete", "exhausted") or
            (status == "exhausted") == bool(counts["exhausted"]), "exhaustion classification")
    if row["work_status"] == "complete":
        d = row["details"]
        # A Yada work item can first split one or more boundary segments.
        extra = d["boundary_splits"] if spec["app"] == "yada" else 0
        require(counts["requests"] > 0 and d["units"] > 0 and 0 <= d["success"] <= d["units"]+extra,
                "inconsistent workload")
        require(spec["smoke"] or full_size(spec["app"], d), "incomplete ++ input")
        if spec["app"] == "labyrinth":
            labyrinth_requests(d, spec["workers"], spec["smoke"], counts["requests"],
                               row["layout"]["reads"])
    histogram(row["hist"])
    require(row["hist"]["n"] == (counts["completed"] if tx else 0), "latency coverage")
    require(len(row["diagnostics"]) == (spec["workers"] if diagnostic else 0),
            "wrong diagnostics")
    for w, d in zip(row["workers"], row["diagnostics"]):
        require(d["attempts"] == w["attempts"] and d["scans"] is not None,
                "diagnostic accounting")
        for flag, key in (("pf", "prefetches"), ("ro", "read_only"), ("rw", "single_reads"),
                          ("rw", "single_writes")):
            require(row["layout"][flag] or not d[key], f"inactive {flag} used")
    if kmeans or (scaling and spec["app"] == "kmeans"):
        kmeans_checks.check(row, counts)
    return counts
