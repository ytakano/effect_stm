"""Validate the experiment grid and reduce trials, never pooling diagnostic timing."""
import csv
import math
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parent
P = (1, 2, 4, 8, 12, 16, 18)
METHODS = "first double probe medium8 adaptive adaptive_hint adaptive_flat busy burst confirm fixed_double".split()
LOADS = "private pairs four eight hot striped change skew delay".split()


def rows(name):
    with (ROOT / f"{name}.csv").open(newline="") as f:
        yield from csv.DictReader(f)


def write(name, records):
    with (ROOT / f"{name}.csv").open("w", newline="") as f:
        out = csv.DictWriter(f, fieldnames=list(records[0]), lineterminator="\n")
        out.writeheader()
        for record in records:
            out.writerow({k: round(v, 6) if isinstance(v, float) else v
                          for k, v in record.items()})


def read(mode, methods, loads, rounds, q, *, prefix="", limit=8, check_busy=("busy", "burst", "confirm")):
    diagnostic = mode == "diagnostic"
    data = {}
    for r in rows(prefix + mode):
        p, phase, trial = [int(r[k]) for k in ("workers", "phase", "round")]
        key = p, r["load"], phase, r["method"], trial
        assert key not in data and r["mode"] == ("diagnostic" if diagnostic else "speed"), key
        m = {k: int(v) for k, v in r.items()
             if k not in ("mode", "load", "method", "worker_exhausted")}
        assert min(m.values()) >= 0 and m["elapsed_ns"] > 0
        n, ok, lost = m["requests"], m["successes"], m["exhausted"]
        failures = list(map(int, r["worker_exhausted"].split("|")))
        assert n == p*q == ok+lost and len(failures) == p
        assert sum(failures) == lost and 0 <= min(failures) <= max(failures) <= q
        assert ok + lost*limit <= m["attempts"] <= limit*n
        joined, won = m["joined"], m["joined_ok"]
        batches, committed = m["batches"], m["batch_ok"]
        assert ok == m["commits"]+won and committed <= batches
        assert committed <= won <= 7*committed
        assert batches-committed <= joined-won <= 7*(batches-committed)
        # Failed requests use the full budget. Followers inherit the leader's
        # attempts, but do not execute a second hot update themselves.
        executed, commits = n-joined, m["commits"]
        physical = m["physical_attempts"]
        assert commits <= executed
        assert commits + limit*(executed-commits) <= physical <= limit*executed
        assert won + limit*(joined-won) <= m["attempts"]-physical <= limit*joined
        assert batches+joined+m["withdrawn"] <= m["cold_attempts"] == n-m["direct"]
        if mode in ("speed", "diagnostic"):
            assert m["local"]+m["patient"] <= m["cold_attempts"]
            assert m["delays"] <= batches
            assert r["load"] == "delay" or m["delays"] == 0
            offers = m["withdrawn"] + joined
            leaders = m["cold_attempts"] - offers
            if diagnostic:
                assert leaders <= m["election_cas"] <= m["cold_attempts"]
                if r["method"] not in check_busy:
                    assert m["election_cas"] == m["cold_attempts"]
                assert m["words"] <= leaders and m["rmws"] <= 7*leaders
            else:
                assert not (m["election_cas"] or m["delays"])
        assert m["p95_ns"] <= m["p99_ns"]
        if diagnostic:
            assert m["p99_ns"] > 0 and m["rmws"] <= 7*n
        else:
            assert m["words"] == m["rmws"] == m["levels"] == m["p99_ns"] == 0
        m.update(worst=max(failures), best=min(failures))
        data[key] = m
    expected = {(p, load, phase, method, trial)
                for p in P for load in loads
                for phase in range(5 if load == "change" else 1)
                for method in methods for trial in range(rounds)}
    assert set(data) == expected, (mode, set(data) ^ expected)
    return data


def rate(r):
    return 1000*r["successes"]/r["elapsed_ns"]


def ratio(a, b):
    return a/b if b else None


def metrics(r):
    n, q = r["requests"], r["requests"]//r["workers"]
    joined, withdrawn = r["joined"], r["withdrawn"]
    return dict(mreq_s=rate(r), limit_pct=100*r["exhausted"]/n,
                attempts=r["attempts"]/n, physical_attempts=r["physical_attempts"]/n,
                width=ratio(r["batches"]+joined, r["batches"]),
                batch_success_pct=ratio(100*r["batch_ok"], r["batches"]),
                withdrawal_pct=ratio(100*withdrawn, withdrawn+joined),
                grouped_pct=100*(r["batches"]+joined)/n,
                direct_pct=100*r["direct"]/n,
                worst_pct=100*r["worst"]/q, best_pct=100*r["best"]/q,
                switches_per_worker=ratio(r.get("switches"), r["workers"]) if "switches" in r else None)


def reduce_trials(values):
    # Undefined ratios stay empty when no trial has a defined denominator.
    return {k: median(valid) if (valid := [r[k] for r in values if r[k] is not None])
            else None for k in values[0]}


def summarize(speed, diagnostic):
    result = []
    for p, load, phase, method, trial in speed:
        if trial:
            continue
        key = p, load, phase, method
        trials = [speed[key + (i,)] for i in range(len(METHODS))]
        tracked = [diagnostic[key + (i,)] for i in range(3)]
        pairs = [rate(t)/rate(speed[p, load, phase, "double", i])
                 for i, t in enumerate(trials)]
        result.append(dict(workers=p, load=load, phase=phase, method=method,
                           **reduce_trials(list(map(metrics, trials))),
                           vs_double=median(pairs), wins=sum(v > 1 for v in pairs),
                           p95_ns=median(r["p95_ns"] for r in tracked),
                           p99_ns=median(r["p99_ns"] for r in tracked),
                           election_cas_per_request=median(r["election_cas"]/r["requests"] for r in tracked),
                           delays=median(r["delays"] for r in tracked),
                           **reduce_trials([{
                               k+"_per_election": ratio(r[k], r["cold_attempts"]-r["joined"]-r["withdrawn"])
                               for k in ("words", "rmws", "levels")} for r in tracked])))
    return result


def scenarios(speed):
    # Closed system with a single saturated destination. Hold the measured
    # successful requests/commit fixed and vary the effective service time.
    out = []
    for method in METHODS:
        anchors = [speed[18, "hot", 0, method, i] for i in range(len(METHODS))]
        for p in (32, 64, 128, 256, 512):
            for penalty in (0, 0.25, 1):
                factor = (1+penalty)**math.log2(p/18)
                out.append(dict(method=method, workers=p, cost_growth_per_doubling=penalty,
                                service_multiplier=factor,
                                estimated_mreq_s=median(rate(r)/factor for r in anchors)))
    return out


def main():
    if not __debug__:
        raise RuntimeError("Run without -O to enable data validation")
    speed = read("speed", METHODS, LOADS, len(METHODS), 6144)
    diagnostic = read("diagnostic", METHODS, LOADS, 3, 3072)
    write("summary", summarize(speed, diagnostic))
    write("scenarios", scenarios(speed))
    for mode, methods, loads in (
            ("pilot", "first double scan4 hint4 long4".split(), ["private", "hot"]),
            ("tuning", "long4 long8 quick8 medium8 flat8 local4".split(), ["hot"])):
        data = read(mode, methods, loads, len(methods), 6144)
        for p in P:
            for load in loads:
                for method in methods:
                    trials = [metrics(data[p, load, 0, method, i]) for i in range(len(methods))]
                    print(mode, p, load, method, reduce_trials(trials))
    legacy = {}
    methods = "first first_double max4 max4_bulk high4 high4_static high4_bulk".split()
    for r in rows("legacy"):
        p, group, trial = [int(r[k]) for k in ("workers", "group", "round")]
        key = p, group, r["variant"], trial
        assert key not in legacy
        n, ok, lost, ns = [int(r[k]) for k in ("requests", "successes", "exhausted", "elapsed_ns")]
        assert n == p*6144 == ok+lost and min(ok, lost) >= 0 and ns > 0
        assert int(r["stage"]) == sorted({min(p, 4), min(p, 8), p}).index(group)
        assert sum(k*int(r[f"batches{k}"]) for k in range(1, 9)) == n
        legacy[key] = dict(mreq_s=1000*ok/ns, limit_pct=100*lost/n,
                           worst_pct=100*int(r["worst_worker_exhausted"])/6144)
    comparisons = []
    for p in P:
        for group in sorted({min(p, 4), min(p, 8), p}):
            for method in methods:
                stats = reduce_trials([legacy.pop((p, group, method, i)) for i in range(7)])
                comparisons.append(dict(workers=p, group=group, method=method, **stats))
    assert not legacy
    write("legacy-summary", comparisons)


if __name__ == "__main__":
    main()
