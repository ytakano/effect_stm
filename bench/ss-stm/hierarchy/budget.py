"""Compare admission decisions within each retry budget, input and phase."""
import argparse
from statistics import median

from summarize import LOADS, metrics, rate, ratio, read, reduce_trials, write

SERIES = {
    "budget": ("double confirm surge ratio learn fixed96 work".split(), 20),
    "pressure": ("surge ratio fixed96 loss breadth".split(), 27),
    "loss-a": ("loss fixed96 deep".split(), 32),
    "loss-b": ("loss fixed96 uniform recent".split(), 32),
    "loss-c": ("loss fixed96 queued".split(), 32),
    "replies": ("uniform compact distributed".split(), 40),
    "composition": ("uniform distributed composed".split(), 40),
    "pipeline": ("uniform pipeline".split(), 46),
}
SERIES["loss-b-repeat"] = SERIES["loss-b"]
BASE = {"learn": "ratio", "work": "fixed96"}
VARIANTS = {"deep", "uniform", "recent", "queued"}
EXECUTION = {"replies": "compact", "composition": "distributed", "pipeline": None}


def checked(series, a, mode, rounds, q):
    methods, offset = SERIES[series]
    data = read(mode, methods, LOADS, rounds, q, prefix=f"{series}/{a}-",
                limit=a, check_busy=set(methods)-{"double"})
    for (p, load, phase, method, i), r in data.items():
        assert r["attempt_limit"] == a and r["input_round"] == i+offset
        assert not (r["group_cas"] or r["pair_exits"])
        assert 0 <= r["changed"] <= r["adjusted"] <= r["direct"]//32
        if series in EXECUTION:
            if series == "pipeline":
                assert max(r["pipeline_passes"], r["pipeline_busy"]) <= r["batches"]
                if mode == "speed" or method == "uniform":
                    assert not (r["pipeline_passes"] or r["pipeline_busy"])
                else:
                    assert r["pipeline_passes"] + r["pipeline_busy"] >= r["batches"]
            for t, n in (("gather_ns", "batches"), ("update_ns", "batches"),
                         ("claim_ns", "joined"), ("withdraw_ns", "withdrawn")):
                if mode == "speed" or not r[n]:
                    assert r[t] == 0
        assert method in BASE or method in VARIANTS or series in EXECUTION or not r["adjusted"]
        if method in VARIANTS or series in EXECUTION:
            assert r["fast_entries"] <= r["adjusted"]
            if method != "recent":
                # These rules can only add early admissions to the loss rule.
                assert r["changed"] <= r["fast_entries"]
            if a <= 8 and (method in ("deep", "uniform") or series in EXECUTION):
                assert not r["changed"]
            if method == "queued" and (p <= 4 or load in ("private", "pairs", "four")
                                       or (load == "change" and phase in (0, 2, 3))):
                assert not r["changed"]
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
    variants = series.startswith("loss-") or series in EXECUTION
    count = len(SERIES[series][0])
    rounds, diagnostics = (2*count, count) if variants else (count, 3)
    if series == "pipeline":
        rounds, diagnostics = 6, 4
    speed = checked(series, a, "speed", rounds, 6144)
    diag = checked(series, a, "diagnostic", diagnostics, 3072)
    for p, load, phase, method, trial in speed:
        if trial:
            continue
        key = dict(attempt_limit=a, workers=p, load=load, phase=phase, method=method)
        runs = [speed[p, load, phase, method, i] for i in range(rounds)]
        tracked = [diag[p, load, phase, method, i] for i in range(diagnostics)]
        summary.append(dict(
            **key, **reduce_trials([metrics(r) for r in runs]),
            fast_per_worker=median(r["fast_entries"]/p for r in runs),
            adjusted=sum(r["adjusted"] for r in runs),
            changed=sum(r["changed"] for r in runs),
            changed_trials=sum(r["changed"] > 0 for r in runs),
            p95_ns=median(r["p95_ns"] for r in tracked),
            p99_ns=median(r["p99_ns"] for r in tracked),
            election_cas_per_request=median(r["election_cas"]/r["requests"] for r in tracked)))
        if series in EXECUTION:
            summary[-1].update(reduce_trials([
                dict(gather_per_batch_ns=ratio(r["gather_ns"], r["batches"]),
                     update_per_batch_ns=ratio(r["update_ns"], r["batches"]),
                     gather_share=ratio(r["gather_ns"], r["gather_ns"]+r["update_ns"]),
                     claim_per_join_ns=ratio(r["claim_ns"], r["joined"]),
                     withdraw_per_request_ns=ratio(r["withdraw_ns"], r["withdrawn"]))
                for r in tracked]))
            baselines = ["uniform"]
            if series == "pipeline":
                summary[-1].update(reduce_trials([
                    dict(pass_pct=ratio(100*r["pipeline_passes"], r["batches"]),
                         busy_pct=ratio(100*r["pipeline_busy"], r["batches"]))
                    for r in tracked]))
            elif method == SERIES[series][0][-1]:
                baselines.append(EXECUTION[series])
        elif variants:
            baselines = ["loss", "fixed96"] if method in VARIANTS else ["loss"]
            if method == "recent":
                baselines.append("uniform")
        else:
            baselines = ["surge"]
        if method in BASE:
            baselines.append(BASE[method])
        if not variants and method in ("loss", "breadth"):
            baselines.extend(("fixed96", "ratio"))
        for baseline in baselines:
            if baseline != method:
                refs = [speed[p, load, phase, baseline, i] for i in range(rounds)]
                pair = dict(**key, baseline=baseline, **compare(runs, refs))
                if variants:
                    pair["relative_p99"] = median(
                        r["p99_ns"]/diag[p, load, phase, baseline, i]["p99_ns"]
                        for i, r in enumerate(tracked))
                comparisons.append(pair)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to enable data validation")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("series", nargs="?", choices=SERIES)
    selection = parser.parse_args().series
    for name in ([selection] if selection else ("budget", "pressure")):
        summary, comparisons = [], []
        limits = (16,) if name == "loss-b-repeat" else (4, 8, 16)
        for limit in limits:
            summarize(name, limit, summary, comparisons)
        write(f"{name}/summary", summary)
        write(f"{name}/paired", comparisons)
