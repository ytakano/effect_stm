"""Recompute all three confirm comparisons, keeping input ranges separate."""
from statistics import median

from summarize import LOADS, metrics, rate, ratio, read, reduce_trials, rows, write

SPANS = (4, 16, 64, 256)


def check_tree():
    seen = set()
    for row in rows("confirm/tree"):
        p, stride = int(row["workers"]), int(row["stride"])
        assert (p, stride) not in seen
        seen.add((p, stride))
        spans = [s for s in SPANS if s < p]
        assert int(row["nodes"]) == sum((p+s-1)//s for s in spans)
        requests = (p+stride-1)//stride
        assert int(row["requests"]) == requests
        commits = (requests+7)//8
        assert int(row["commits"]) == int(row["root_cas"]) == commits
        assert int(row["group_cas"]) == len(spans)*commits
    assert seen == {(p, s) for p in (1, 4, 5, 16, 18, 32, 64, 65, 128, 256, 257, 511, 512)
                    for s in (1, 73)}


def checked(prefix, methods, mode, rounds, q):
    data = read(mode, methods, LOADS, rounds, q, prefix=prefix,
                check_busy=set(methods)-{"double"})
    for (p, _, _, method, _), r in data.items():
        depth = sum(s < p for s in SPANS) if method == "tree" else 0
        if mode == "speed":
            assert r["group_cas"] == 0
        assert depth*r["election_cas"] <= r["group_cas"] <= depth*r["cold_attempts"]
        assert method in ("surge", "surge160", "surge192", "combined", "steady") or not r["fast_entries"]
        assert method in ("exit", "combined", "steady") or not r["pair_exits"]
        assert r["fast_entries"]+r["pair_exits"] <= r["switches"] <= p*q//32
        pairs = r["pair_batches"]
        wider = r["batches"] - pairs
        assert wider >= 0 and pairs + 2*wider <= r["joined"] <= pairs + 7*wider
    return data


def summarize(prefix, variants):
    methods = ("double burst confirm surge " + variants).split()
    speed = checked(prefix, methods, "speed", len(methods), 6144)
    diag = checked(prefix, methods, "diagnostic", 3, 3072)
    summary = []
    for p, load, phase, method, trial in speed:
        if trial:
            continue
        key = p, load, phase, method
        runs = [speed[key + (i,)] for i in range(len(methods))]
        ref = [speed[p, load, phase, "confirm", i] for i in range(len(methods))]
        tracked = [diag[key + (i,)] for i in range(3)]
        paired = [rate(a)/rate(b) for a, b in zip(runs, ref)]
        summary.append(dict(
            workers=p, load=load, phase=phase, method=method,
            **reduce_trials([dict(metrics(r), pair_pct=ratio(100*r["pair_batches"], r["batches"]),
                                  fast_per_worker=r["fast_entries"]/p, exits_per_worker=r["pair_exits"]/p)
                             for r in runs]),
            vs_confirm=median(paired), wins=sum(v > 1 for v in paired),
            fewer_exhausted=sum(a["exhausted"] < b["exhausted"] for a, b in zip(runs, ref)),
            limit_delta_pp=median(100*(a["exhausted"]-b["exhausted"])/a["requests"]
                                  for a, b in zip(runs, ref)),
            worst_delta_pp=median(100*(a["worst"]-b["worst"])/6144 for a, b in zip(runs, ref)),
            **reduce_trials([dict(p95_ns=r["p95_ns"], p99_ns=r["p99_ns"], delays=r["delays"],
                                  root_cas_per_request=r["election_cas"]/r["requests"],
                                  group_cas_per_request=r["group_cas"]/r["requests"],
                                  total_election_cas_per_request=(r["election_cas"]+r["group_cas"])/r["requests"])
                             for r in tracked])))
    write(prefix+"summary", summary)
    return speed


def compare_surge(series):
    # Only match runs inside one build and one round. Do not pool elapsed times.
    comparisons = []
    for p, load, phase, method, trial in series[0]:
        if method != "surge" or trial:
            continue
        key = p, load, phase
        pairs = [(runs[key + ("surge", i)], runs[key + ("confirm", i)])
                 for runs, count in zip(series, (7, 7, 6), strict=True) for i in range(count)]
        rates = [rate(a)/rate(b) for a, b in pairs]
        comparisons.append(dict(
            workers=p, load=load, phase=phase, trials=len(pairs), vs_confirm=median(rates),
            wins=sum(v > 1 for v in rates),
            fewer_exhausted=sum(a["exhausted"] < b["exhausted"] for a, b in pairs),
            better_worst=sum(a["worst"] < b["worst"] for a, b in pairs),
            wins_both=sum(rate(a) > rate(b) and a["exhausted"] < b["exhausted"] for a, b in pairs),
            limit_delta_pp=median(100*(a["exhausted"]-b["exhausted"])/a["requests"] for a, b in pairs),
            worst_delta_pp=median(100*(a["worst"]-b["worst"])/6144 for a, b in pairs)))
    write("confirm/surge-paired", comparisons)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to enable data validation")
    check_tree()
    compare_surge([
        summarize("confirm/", "exit combined tree"),
        summarize("confirm/refine-", "exit combined steady"),
        summarize("confirm/threshold-", "surge160 surge192"),
    ])
