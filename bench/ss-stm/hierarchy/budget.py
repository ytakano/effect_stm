"""Compare admission decisions within each retry budget, input and phase."""
from statistics import median

from summarize import LOADS, metrics, rate, read, reduce_trials, write

SERIES = {
    "budget": ("double confirm surge ratio learn fixed96 work".split(), 20),
    "pressure": ("surge ratio fixed96 loss breadth".split(), 27),
}
BASE = {"learn": "ratio", "work": "fixed96"}


def checked(series, a, mode, rounds, q):
    methods, offset = SERIES[series]
    data = read(mode, methods, LOADS, rounds, q, prefix=f"{series}/{a}-",
                limit=a, check_busy=set(methods)-{"double"})
    for (p, load, phase, method, i), r in data.items():
        assert r["attempt_limit"] == a and r["input_round"] == i+offset
        assert not (r["group_cas"] or r["pair_exits"])
        assert 0 <= r["changed"] <= r["adjusted"] <= r["direct"]//32
        assert method in BASE or not r["adjusted"]
        assert method not in ("double", "confirm") or not r["fast_entries"]
        assert r["fast_entries"] <= r["switches"] <= p*q//32
        assert r["fast_entries"] <= r["direct"]//32
        assert method != "double" or not (r["cold_attempts"] or r["switches"])
        if load == "private" or p == 1 or (load == "change" and phase == 0):
            assert r["direct"] == r["requests"] == r["successes"]
        pairs = r["pair_batches"]
        wider = r["batches"] - pairs
        assert wider >= 0 and pairs + 2*wider <= r["joined"] <= pairs + 7*wider
    return data


def compare(runs, refs):
    pairs = list(zip(runs, refs, strict=True))
    speeds = [rate(r)/rate(b) for r, b in pairs]
    return dict(relative_rate=median(speeds), wins=sum(v > 1 for v in speeds),
                fewer_failures=sum(r["exhausted"] < b["exhausted"] for r, b in pairs),
                wins_both=sum(rate(r) > rate(b) and r["exhausted"] < b["exhausted"]
                              for r, b in pairs),
                limit_delta_pp=median(100*(r["exhausted"]-b["exhausted"])/r["requests"]
                                      for r, b in pairs),
                worst_delta_pp=median(100*(r["worst"]-b["worst"])*r["workers"]/r["requests"]
                                      for r, b in pairs))


def summarize(series, a, summary, comparisons):
    rounds = len(SERIES[series][0])
    speed = checked(series, a, "speed", rounds, 6144)
    diag = checked(series, a, "diagnostic", 3, 3072)
    for p, load, phase, method, trial in speed:
        if trial:
            continue
        key = dict(attempt_limit=a, workers=p, load=load, phase=phase, method=method)
        runs = [speed[p, load, phase, method, i] for i in range(rounds)]
        tracked = [diag[p, load, phase, method, i] for i in range(3)]
        summary.append(dict(
            **key, **reduce_trials([metrics(r) for r in runs]),
            fast_per_worker=median(r["fast_entries"]/p for r in runs),
            adjusted=sum(r["adjusted"] for r in runs),
            changed=sum(r["changed"] for r in runs),
            changed_trials=sum(r["changed"] > 0 for r in runs),
            p95_ns=median(r["p95_ns"] for r in tracked),
            p99_ns=median(r["p99_ns"] for r in tracked),
            election_cas_per_request=median(r["election_cas"]/r["requests"] for r in tracked)))
        baselines = ["surge"]
        if method in BASE:
            baselines.append(BASE[method])
        if method in ("loss", "breadth"):
            baselines.extend(("fixed96", "ratio"))
        for baseline in baselines:
            if baseline != method:
                refs = [speed[p, load, phase, baseline, i] for i in range(rounds)]
                comparisons.append(dict(**key, baseline=baseline, **compare(runs, refs)))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to enable data validation")
    for name in SERIES:
        summary, comparisons = [], []
        for limit in (4, 8, 16):
            summarize(name, limit, summary, comparisons)
        write(f"{name}/summary", summary)
        write(f"{name}/paired", comparisons)
