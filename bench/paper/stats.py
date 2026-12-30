"""Paper statistics. Histogram ranks never expand to individual requests."""
from bisect import bisect_left
from collections import Counter
from itertools import accumulate


def require(ok, message):
    if not ok:
        raise ValueError(message)


def ratio(a, b):
    return a / b if a is not None and b else None


def index(value):
    shift = max(0, value.bit_length() - 9)
    return (value >> shift) + shift * 256


def interval(bucket):
    """Inclusive integer ns bounds. Buckets 0..511 are exact."""
    shift = max(0, bucket // 256 - 1)
    lo = (bucket - 256 * shift) << shift
    return lo, lo + (1 << shift) - 1


def histogram(data):
    n, total, lo, hi = (data[k] for k in ("n", "sum", "min", "max"))
    require(type(n) is int and 0 <= n <= 7 * 2**32 and type(total) is int, "invalid count")
    bins = Counter()
    last = -1
    for i, count in data["bins"]:
        require(type(i) is int and last < i < 57*256 and type(count) is int
                and 0 < count <= n, "duplicate, negative or unordered bucket")
        last = i
        bins[i] = count
    require(bins.total() == n, "inconsistent histogram")
    if n:
        require(type(lo) is int and type(hi) is int and 0 <= lo <= hi < 2**64
                and index(lo) == min(bins) and index(hi) == max(bins)
                and (n > 1 or lo == hi), "invalid extrema")
        # Reserve one occurrence of each exact extremum. Both may fall
        # in the same bucket, including a singleton distribution.
        lower = upper = lo + (hi if n > 1 else 0)
        for i, count in bins.items():
            a, b = interval(i)
            other = count - (i == index(lo)) - (n > 1 and i == index(hi))
            lower += max(a, lo) * other
            upper += min(b, hi) * other
        require(lower <= total <= upper, "invalid moments")
    else:
        require(lo is hi is None and total == 0, "invalid empty histogram")
    return bins


def distribution(counts, total, minimum, maximum):
    """Weighted Type 7, one sorted pass, no independent-request inference."""
    if not counts:
        return {"n": 0, "sum": 0}
    xs = sorted(counts)
    ranks = list(accumulate(counts[x] for x in xs))
    n = ranks[-1]

    def at(k):
        return xs[bisect_left(ranks, k+1)]

    def q(permille):
        k, r = divmod((n - 1) * permille, 1000)
        a = at(k)
        return a if not r else a + (at(k+1) - a) * r / 1000

    q1, median, q3 = q(250), q(500), q(750)
    margin = 1.5 * (q3 - q1)
    inside = [x for x in xs if q1-margin <= x <= q3+margin]
    outliers = n - sum(counts[x] for x in inside)
    return dict(n=n, sum=total, minimum=minimum, maximum=maximum,
                lower=inside[0], upper=inside[-1], q1=q1, median=median, q3=q3,
                mean=total / n, p95=q(950), p99=q(990), p999=q(999),
                outliers=outliers, outlier_rate=outliers/n)


def pooled(rows, mode):
    if mode == "task":
        ns = [row["elapsed_ns"] for row in rows]
        require(all(type(x) is int and x > 0 for x in ns), "bad task time")
        return distribution(Counter(ns), sum(ns), min(ns, default=None), max(ns, default=None))
    require(mode == "tx", "unknown mode")
    counts = Counter()
    total = 0
    low, high = 2**64, 0
    for row in rows:
        h = row["hist"]
        counts.update(histogram(h))
        if h["n"]:
            total += h["sum"]
            low = min(low, h["min"])
            high = max(high, h["max"])
    approx = Counter()
    for bucket, count in counts.items():
        a, b = interval(bucket)
        approx[(max(a, low) + min(b, high)) / 2] += count
    return distribution(approx, total, low, high)


def counters(rows, engine, mode):
    result = Counter()
    for row in rows:
        for w in row["workers"]:
            result.update(w)
    c = dict(result)
    if engine == "mutex":
        return {k: c[k] for k in ("requests", "completed") if k in c}
    if "max_calls" in c:
        c["max_calls"] = max(w["max_calls"] for row in rows for w in row["workers"])
    c.update(limit_rate=ratio(result["hit_limit"], result["requests"]),
             conflict_rate=ratio(result["conflicts"], result["attempts"]),
             attempts_per_completion=ratio(result["attempts"], result["completed"]),
             unfinished_rate=ratio(result["exhausted"], result["requests"]))
    if engine in ("single", "multi"):
        for col in ("active", "eligible", "leaders", "members"):
            c[col+"_rate"] = ratio(result[col], result["calls"])
        c["alternate_rate"] = ratio(result["alternate_join"], result["alternate_cas"])
        c["group_size"] = ratio(result["followers"]+result["batches"], result["batches"])
        if mode == "tx":
            c["mean_wait_ns"] = ratio(result["wait_ns"], result["waits"])
        else:
            for key in ("wait_ns", "waits"):
                c.pop(key, None)
    else:
        for key in ("active", "eligible", "leaders", "members", "entered", "exited",
                    "alternate_cas", "alternate_join", "batches", "followers", "wait_ns", "waits"):
            c.pop(key, None)
    return c


def paired(reference, target, mode):
    """Inputs are maps from completed repetition numbers to checked rows."""
    reps = sorted(reference.keys() & target.keys())
    a, b = (pooled([data[r] for r in reps], mode).get("median") for data in (reference, target))
    return dict(pairs=len(reps), reference_ns=a, target_ns=b, speedup=ratio(a, b))


def repetition_ratios(reference, target):
    """Describe matched round medians, distinct from a ratio of pooled medians."""
    reps = sorted(reference.keys() & target.keys())
    ratios = [reference[r]/target[r] for r in reps if target[r] and reference[r] is not None]
    spread = distribution(Counter(ratios), sum(ratios),
                          min(ratios, default=None), max(ratios, default=None))
    return dict(ratio_pairs=len(ratios), faster=sum(x > 1 for x in ratios),
                equal=sum(x == 1 for x in ratios), slower=sum(x < 1 for x in ratios),
                ratio_q1=spread.get("q1"), ratio_median=spread.get("median"),
                ratio_q3=spread.get("q3"))


def diagnostics(row):
    totals = Counter()
    for worker in row["diagnostics"]:
        require(all(type(x) is int and x >= 0 for x in worker.values()), "missing diagnostic")
        totals.update(worker)
    require(totals["prefetches"] <= totals["prefetched_words"] <= 16*totals["prefetches"]
            and max(totals["prefetches"], totals["read_only"]) <= totals["attempts"],
            "prefix or read-only accounting")
    for op in ("read", "write"):
        require(totals[f"single_{op}s"] <= totals[f"single_{op}_hints"] <= totals["attempts"],
                "single-word accounting")
    per_attempt = {k+"_per_attempt": ratio(totals[k], totals["attempts"]) for k in
                   ("single_reads", "single_writes", "scans", "read_registrations",
                    "rechecked_versions")}
    return {**totals, **per_attempt, "pf_per_attempt": ratio(totals["prefetches"], totals["attempts"]),
            "ro_per_attempt": ratio(totals["read_only"], totals["attempts"]),
            "read_hit_rate": ratio(totals["single_reads"], totals["single_read_hints"]),
            "write_hit_rate": ratio(totals["single_writes"], totals["single_write_hints"])}
