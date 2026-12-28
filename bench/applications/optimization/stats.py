"""Paired medians, two-sided sign intervals and the predeclared decision rule."""
import math
from statistics import median, quantiles

from bench.stamp.schedule import READ_FEATURES
from ..records import require

# One-based lower rank. The upper rank is n + 1 - k.
RANK = {12: 3, 24: 7}
FIELDS = ("n", "median", "q1", "q3", "low", "high")
GUARDS = {"speed": (">=", .97), "p99": ("<=", 1.05),
          "success": (">=", -.01), "limit": ("<=", .01)}
PASS, HOLD, REJECT = "pass", "hold", "reject"
KEY = ("suite", "app", "input", "method", "workers")
STAMP = {("stamp", app, i, method, n)
         for app in ("vacation", "intruder", "labyrinth", "kmeans")
         for method in (("ss", "ss-grouped") if app in ("labyrinth", "kmeans") else ("ss",))
         for i in (0, 1) for n in (1, 3, 5, 7)}
SHORT = {("short", load, None, method, n)
         for load in ("read8", "private-inc", "hot-inc") for method in ("ss", "ss-grouped") for n in (1, 7)}
CONDITIONS = STAMP | SHORT
PRIMARY_METHOD = {"reread": "ss", "index": "ss-grouped", **dict.fromkeys(READ_FEATURES, "ss")}


def identity(row):
    return tuple(row[k] for k in KEY)


def check_conditions(rows, expected=CONDITIONS):
    require(len(rows) == len(expected) and {identity(row) for row in rows} == expected,
            "missing, duplicate or out-of-scope condition")


def ratio(x, y):
    return None if x is None or not y else x/y


def fraction_delta(right, left, numerator, denominator):
    a, b = right[numerator], right[denominator]
    c, d = left[numerator], left[denominator]
    if None in (a, b, c, d) or not (b and d):
        return None
    # Form the exact integer cross-product before comparing against a percentage point.
    return (a*d - c*b)/(b*d)


def interval(values, pairs):
    require(pairs in RANK and len(values) == pairs, "wrong pair count")
    data = sorted(x for x in values if x is not None)
    require(all(type(x) in (int, float) and math.isfinite(x) for x in data), "non-finite measurement")
    count = len(data)
    mid = median(data) if count else None
    if count >= 2:
        q1, _, q3 = quantiles(data, n=4, method="inclusive")
    else:
        q1 = q3 = mid
    k = RANK[pairs]
    lo, hi = (data[k-1], data[-k]) if count == pairs else (None, None)
    return dict(n=count, median=mid, q1=q1, q3=q3, low=lo, high=hi)


def summary(prefix, values, pairs):
    return {prefix+"_"+key: value for key, value in interval(values, pairs).items()}


def classify(lo, hi, direction, target):
    require(direction in ("<=", ">="), "unknown threshold")
    if lo is None or hi is None:
        return HOLD
    require(lo <= hi, "reversed interval")
    if direction == ">=":
        return PASS if lo >= target else REJECT if hi < target else HOLD
    return PASS if hi <= target else REJECT if lo > target else HOLD


def combine(results):
    states = set(results)
    require(states <= {REJECT, HOLD, PASS}, "unknown decision")
    if REJECT in states:
        return REJECT
    return PASS if states == {PASS} else HOLD


def metrics(row):
    require(row["suite"] in ("stamp", "short"), "unknown benchmark")
    return tuple(GUARDS) if row["suite"] == "stamp" else ("speed", "p99")


def primary(row, candidate):
    return (row["suite"] == "stamp" and row["workers"] == 7 and row["app"] == "labyrinth"
            and row["input"] == 1 and row["method"] == PRIMARY_METHOD[candidate])


def precision_checks(aa):
    """An A/A miss limits the precision of the experiment, never rejects an algorithm."""
    return {k+"_status": PASS if classify(aa[k+"_low"], aa[k+"_high"], *GUARDS[k]) == PASS else HOLD
            for k in metrics(aa)}


def precision(aa):
    return all(value == PASS for value in precision_checks(aa).values())


def required_pairs(conditions):
    check_conditions(conditions)
    require(all(c["comparison"] == "aa" and c["pairs"] == 12 for c in conditions),
            "need the initial 12 pairs of A/A")
    return 12 if all(precision(c) for c in conditions) else 24


def decide(aa, ab, candidate, applied=True):
    """A precision failure affects the entire condition, including its primary metric."""
    require(candidate in PRIMARY_METHOD, "unknown candidate")
    major = primary(ab, candidate)
    role = "primary" if major else "regression"
    accurate = precision(aa)
    states = {}
    for k in metrics(ab):
        direction, target = GUARDS[k]
        if k == "speed" and major:
            target = 1.05
        state = classify(ab[k+"_low"], ab[k+"_high"], direction, target)
        states[k+"_status"] = state if accurate else HOLD
    decision = combine(states.values())
    if major and not applied:
        decision = HOLD
    return dict(role=role, accurate=accurate, applied=applied if major else None,
                decision=decision, **states)
