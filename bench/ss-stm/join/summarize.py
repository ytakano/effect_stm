"""Validate a complete ss_stm_join run and compare matching rounds."""
import argparse
import csv
from itertools import product
from pathlib import Path
from statistics import geometric_mean, median

ROOT = Path(__file__).resolve().parent
MODES = "direct split delegate fuse uniform_delegate uniform_fuse spin uniform_spin".split()
COMPARISONS = [
    ("split", "direct"), ("delegate", "split"), ("delegate", "direct"),
    ("fuse", "delegate"), ("fuse", "direct"),
    ("uniform_delegate", "direct"), ("uniform_fuse", "uniform_delegate"),
    ("uniform_fuse", "direct"), ("spin", "split"), ("spin", "direct"),
    ("delegate", "spin"), ("fuse", "spin"), ("uniform_spin", "direct"),
    ("uniform_delegate", "uniform_spin"), ("uniform_fuse", "uniform_spin"),
]
LATE_MODES = "direct uniform_spin delegate fuse late uniform_delegate uniform_fuse uniform_late".split()
LATE_COMPARISONS = [
    ("late", "fuse"), ("late", "delegate"), ("late", "direct"),
    ("uniform_late", "uniform_fuse"), ("uniform_late", "uniform_delegate"),
    ("uniform_late", "uniform_spin"), ("uniform_late", "direct"),
    ("uniform_delegate", "uniform_spin"), ("uniform_delegate", "direct"),
    ("uniform_fuse", "uniform_delegate"),
]
HYBRID_MODES = ("direct uniform_spin delegate late hybrid "
                "uniform_delegate uniform_late uniform_hybrid").split()
HYBRID_COMPARISONS = [
    ("hybrid", "delegate"), ("hybrid", "late"), ("hybrid", "direct"),
    ("uniform_hybrid", "uniform_delegate"), ("uniform_hybrid", "uniform_late"),
    ("uniform_hybrid", "uniform_spin"), ("uniform_hybrid", "direct"),
    ("uniform_hybrid", "hybrid"), ("uniform_delegate", "uniform_spin"),
    ("uniform_delegate", "direct"), ("uniform_late", "uniform_delegate"),
]
# Each ordered pair of methods occurs once in consecutive positions.
HYBRID_ORDER = (0, 1, 7, 2, 6, 3, 5, 4)
WIDTH_MODES = "direct uniform_spin uniform_delegate uniform_w2 uniform_w4 uniform_w8 w4 w8".split()
WIDTH_COMPARISONS = [
    (m, b) for m in ("uniform_w2", "uniform_w4", "uniform_w8")
    for b in ("direct", "uniform_spin", "uniform_delegate", "uniform_w2")
    if m != b
] + [("uniform_w8", "uniform_w4"), ("w8", "w4"),
     ("uniform_w4", "w4"), ("uniform_w8", "w8"), ("uniform_delegate", "direct")]
RETAIN_MODES = ("direct uniform_spin uniform_delegate uniform_w8 "
                "uniform_keep2 uniform_keep3 keep2 keep3").split()
RETAIN_COMPARISONS = [
    (m, b) for m in ("uniform_w8", "uniform_keep2", "uniform_keep3")
    for b in ("direct", "uniform_spin", "uniform_delegate", "uniform_w8")
    if m != b
] + [("uniform_keep3", "uniform_keep2"), ("keep3", "keep2"),
     ("uniform_keep2", "keep2"), ("uniform_keep3", "keep3"), ("uniform_delegate", "direct")]
CASES = list(product([8, 16], [2, 8, 18], ["hot", "reject", "pairs", "overflow"]))
Q = 6144
ROUNDS = range(8)
RUNS = ("speed", "repeat", "run3", "run4", "run5", "run6")


def check_hybrid(r):
    n, a, fail, abort = (r[k] for k in ("requests", "limit", "exhausted", "aborted"))
    pairs, fallback, both = (r[k] for k in ("leaders", "fallbacks", "exhausted_pairs"))
    attempts = r["attempts"]
    assert a >= 3 and 0 <= both <= fallback <= pairs
    # Every match shares exactly one attempt. Each member of a pair that
    # completes in H spends exactly two attempts including its first failure.
    assert attempts - r["physical_attempts"] == pairs
    completed = pairs - fallback
    solo = n - abort - 2*pairs
    assert solo >= 0
    assert attempts <= abort + 4*completed + a*(solo + 2*fallback)
    # A fallback pair can exhaust one or both members. A partial success
    # (one Ok, one Arithmetic) rules out either member exhausting.
    most_in_pairs = min(fail, both + min(fallback, pairs - r["partial"]))
    assert fail - most_in_pairs <= solo
    # Charge the initial attempts, two more per matched pair for H, and
    # two for the first independent retries. Exhausted members cost A in all.
    minimum = n + 2*pairs + 2*fallback + (a-1)*fail - 2*most_in_pairs
    assert attempts >= minimum


def group_capacity(r, cap):
    # A private debit cannot cause a conflict. At least one other worker
    # must have updated or locked the shared credit during the first tries.
    sharing = 2 if r["load"] == "pairs" else r["workers"]
    return min(cap, sharing - 1)


def check_width(r):
    mode = r["mode"].removeprefix("uniform_")
    cap = {"direct": 1, "spin": 1, "delegate": 2, "w2": 2, "w4": 4, "w8": 8}[mode]
    possible = group_capacity(r, cap)
    leaders, joined, peak, full, four, eight = (
        r[k] for k in ("leaders", "joined", "max_width", "full_groups", "groups4", "groups8"))
    assert 0 <= eight <= four <= leaders
    assert 0 <= peak <= possible
    assert (peak >= 2) == bool(leaders) and peak != 1
    assert (peak >= 4) == bool(four) and (peak == 8) == bool(eight)
    assert full == {1: 0, 2: leaders, 4: four, 8: eight}[cap]
    # A group of size 2, 4 or 8 has at least 1, 3 or 7 followers.
    minimum = leaders + 2*four + 4*eight
    if peak:
        minimum += peak - (8 if eight else 4 if four else 2)
    maximum = ((leaders-four)*min(2, peak-1)
               + (four-eight)*min(6, peak-1) + 7*eight)
    assert minimum <= joined <= maximum
    return dict(joined=joined, max_width=peak, full_groups=full, groups4=four, groups8=eight)


def check_retain(r):
    mode = r["mode"].removeprefix("uniform_")
    turns = {"keep2": 2, "keep3": 3}.get(mode, 1)
    width = {"direct": 1, "spin": 1, "delegate": 2}.get(mode, 8)
    leaders, joined, kept, extra, later, peak = (
        r[k] for k in ("leaders", "joined", "retained", "extra_groups", "extra_joined", "max_turns"))
    assert 0 <= kept <= leaders
    assert kept <= extra <= (turns-1)*kept
    assert peak == bool(leaders) + bool(kept) + (extra > kept)
    # The last peer of the preceding group cannot start again until the
    # leader has finished its last update before the next exchange.
    peers = group_capacity(r, width) - 1
    assert leaders <= joined-later <= peers*leaders
    assert extra <= later <= peers*extra
    return dict(joined=joined, retained=kept, extra_groups=extra, extra_joined=later,
                max_turns=peak)


def check_matched(r):
    matched = r["leaders"] + r["joined"]
    assert matched <= min(r["active"], r["requests"] - r["aborted"])
    assert r["attempts"] <= r["aborted"] + (r["requests"]-r["aborted"])*r["limit"]
    assert r["attempts"] >= r["requests"] + (r["limit"]-1)*r["exhausted"] + max(
        0, matched - r["exhausted"])
    return 100*matched/r["requests"]


def read(filename="speed.csv", modes=MODES, rounds=ROUNDS):
    if not __debug__:
        raise RuntimeError("Validation requires Python assertions")
    hybrid = modes == HYBRID_MODES
    grouped = modes in (WIDTH_MODES, RETAIN_MODES)
    data = {}
    with (ROOT / filename).open(newline="") as f:
        for row in csv.DictReader(f):
            r = {k: v if k in ("mode", "load") else int(v) for k, v in row.items()}
            a, p, load, mode = (r[k] for k in ("limit", "workers", "load", "mode"))
            key = a, p, load, mode, r["round"]
            assert key not in data
            n, ok, abort, fail, worst, attempts, physical, active, leaders, ns = (
                r[k] for k in ("requests", "successes", "aborted", "exhausted", "worst",
                               "attempts", "physical_attempts", "active", "leaders", "ns"))
            arithmetic = r["arithmetic"]
            partial, both = (0, 0) if grouped else (r["partial"], r["exhausted_pairs"])
            assert n == p*Q == ok + abort + fail + arithmetic and ok > 0 and ns > 0
            assert 0 <= worst <= min(Q, fail) and fail <= p*worst
            invalid = p*(Q//7) if load == "reject" else 0
            assert abort == invalid
            overflow = p*(Q//7) if load == "overflow" else 0
            assert 0 <= arithmetic <= overflow <= arithmetic + fail
            assert 0 <= partial <= min(ok, arithmetic) and 0 <= 2*both <= fail
            assert partial + both <= leaders
            assert n + (a-1)*fail <= attempts <= n*a
            assert 0 <= leaders*2 <= active <= n
            if mode.startswith("uniform_"):
                assert active <= n - 32*p and active % 32 == 0
            else:
                assert active == (0 if mode == "direct" else n)
            if mode in ("direct", "split", "spin", "uniform_spin"):
                assert leaders == 0
            if hybrid and not mode.endswith("hybrid"):
                assert r["fallbacks"] == 0
            if mode.endswith("hybrid"):
                check_hybrid(r)
            elif mode.endswith(("fuse", "late")):
                shared = attempts - physical
                assert (a-1)*both + leaders-both <= shared <= (a-1)*leaders
                # Each shared retry is one physical attempt. Unmatched
                # exhausted requests also spend their full retry budget.
                assert physical >= n + shared + (a-1)*(fail-2*both)
                assert 2*(leaders-both) <= ok + arithmetic
            else:
                assert physical == attempts
            assert n <= physical <= attempts
            data[key] = dict(mreq_s=ok*1000/ns, limit_pct=100*fail/n, worst_pct=100*worst/Q,
                             abort_pct=100*abort/n, attempts=attempts/n,
                             physical_attempts=physical/n, active_pct=100*active/n,
                             matched_pct=200*leaders/n, arithmetic_pct=100*arithmetic/n,
                             regular_limit_pct=100*(fail-overflow+arithmetic)/(n-invalid-overflow),
                             partial=partial, exhausted_pairs=both, leaders=leaders,
                             fallbacks=r.get("fallbacks", 0), exhausted=fail)
            if grouped:
                data[key]["groups"] = check_width(r) if modes == WIDTH_MODES else check_retain(r)
                data[key]["matched_pct"] = check_matched(r)
    offsets = HYBRID_ORDER if hybrid or grouped else range(len(modes))
    expected = [(*case, modes[(i+j) % len(modes)], i) for case in CASES
                for i in rounds for j in offsets]
    assert list(data) == expected, f"Missing, unexpected or out-of-order rows in {filename}"
    return data


def write(name, rows):
    with (ROOT / name).open("w", newline="") as f:
        writer = csv.DictWriter(f, rows[0], lineterminator="\n")
        writer.writeheader()
        for row in rows:
            writer.writerow({k: round(v, 6) if isinstance(v, float) else v for k, v in row.items()})


def summarize(data, modes, comparisons, summary, paired, run=None):
    for a, p, load in CASES:
        case = dict(limit=a, workers=p, load=load)
        if run is not None:
            case["run"] = run
        runs = {m: [data[a, p, load, m, i] for i in ROUNDS] for m in modes}
        for m, trials in runs.items():
            metrics = {k: median(t[k] for t in trials)
                       for k in trials[0]
                       if k not in ("partial", "exhausted_pairs", "leaders", "fallbacks",
                                    "exhausted", "groups")}
            if modes in (WIDTH_MODES, RETAIN_MODES):
                leaders = sum(t["leaders"] for t in trials)
                stats = [t["groups"] for t in trials]
                peak = "max_width" if modes == WIDTH_MODES else "max_turns"
                totals = {k: sum(s[k] for s in stats) for k in stats[0] if k != peak}
                totals[peak] = max(s[peak] for s in stats)
                mean = 1+totals["joined"]/leaders if leaders else None
                if modes == WIDTH_MODES:
                    totals.update(mean_width=mean)
                else:
                    totals.update(requests_per_leader=mean,
                                  retained_pct=100*totals["retained"]/leaders if leaders else None)
                summary.append(dict(**case, mode=m, **metrics, leaders=leaders, **totals))
                continue
            if run is not None:
                leaders = sum(t["leaders"] for t in trials)
                both = sum(t["exhausted_pairs"] for t in trials)
                metrics.update(total_pairs=leaders,
                               both_limit_pct=100*both/leaders if leaders else None)
                if modes == HYBRID_MODES:
                    count = sum(t["fallbacks"] for t in trials)
                    metrics.update(total_fallbacks=count,
                                   fallback_pct=100*count/leaders
                                   if leaders and m.endswith("hybrid") else None)
            summary.append(dict(**case, mode=m, **metrics,
                                total_partial=sum(t["partial"] for t in trials),
                                total_exhausted_pairs=sum(t["exhausted_pairs"] for t in trials)))
        for m, ref in comparisons:
            pairs = list(zip(runs[m], runs[ref], strict=True))
            rates = [t["mreq_s"]/b["mreq_s"] for t, b in pairs]
            paired.append(dict(
                **case, mode=m, baseline=ref, relative_rate=median(rates),
                wins=sum(r > 1 for r in rates),
                fewer_failures=sum(t["limit_pct"] < b["limit_pct"] for t, b in pairs),
                # Subtract integer counts first so a tied median is exactly zero.
                limit_delta_pp=100*median(t["exhausted"]-b["exhausted"] for t, b in pairs)/(p*Q),
                regular_limit_delta_pp=median(t["regular_limit_pct"]-b["regular_limit_pct"]
                                              for t, b in pairs),
                worst_delta_pp=median(t["worst_pct"]-b["worst_pct"] for t, b in pairs),
                physical_delta=median(t["physical_attempts"]-b["physical_attempts"]
                                      for t, b in pairs)))


def compare_launches(paired):
    """Give each launch equal weight, preserving within-round comparisons."""
    groups = {}
    for row in paired:
        key = tuple(row[k] for k in ("limit", "workers", "load", "mode", "baseline"))
        groups.setdefault(key, []).append(row)
    for (a, p, load, mode, baseline), rows in groups.items():
        assert [r["run"] for r in rows] == list(RUNS)
        rates = [100*(r["relative_rate"]-1) for r in rows]
        limits = [r["limit_delta_pp"] for r in rows]
        yield dict(limit=a, workers=p, load=load, mode=mode, baseline=baseline,
                   rate_change_pct=median(rates), rate_min_pct=min(rates), rate_max_pct=max(rates),
                   faster_runs=sum(v > 0 for v in rates), limit_delta_pp=median(limits),
                   fewer_failures_runs=sum(v < 0 for v in limits),
                   faster_rounds=sum(r["wins"] for r in rows),
                   fewer_failures_rounds=sum(r["fewer_failures"] for r in rows))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    series = parser.add_mutually_exclusive_group()
    series.add_argument("--late", action="store_true", help="compare destination-last runs")
    series.add_argument("--hybrid", action="store_true", help="compare one fused try then delegation")
    series.add_argument("--width", action="store_true", help="compare delegation capacities")
    series.add_argument("--retain", action="store_true", help="compare leader retention limits")
    args = parser.parse_args()
    summary, paired = [], []
    if args.width or args.retain or args.hybrid:
        if args.width:
            name, modes, comparisons = "width", WIDTH_MODES, WIDTH_COMPARISONS
            base, candidates = "uniform_delegate", ("uniform_w2", "uniform_w4", "uniform_w8")
        elif args.retain:
            name, modes, comparisons = "retain", RETAIN_MODES, RETAIN_COMPARISONS
            base, candidates = "uniform_w8", ("uniform_keep2", "uniform_keep3")
        else:
            name, modes, comparisons = "hybrid", HYBRID_MODES, HYBRID_COMPARISONS
            base, candidates = None, ()
        for folder in (name, f"{name}/initial"):
            if folder != name and not (ROOT / folder).exists():
                continue
            summary, paired = [], []
            for run in RUNS:
                data = read(f"{folder}/{run}.csv", modes)
                summarize(data, modes, comparisons, summary, paired, run)
            launches = list(compare_launches(paired))
            write(f"{folder}/launches.csv", launches)
            write(f"{folder}/summary.csv", summary)
            write(f"{folder}/paired.csv", paired)
            for mode in candidates:
                ratios = [1 + r["rate_change_pct"]/100 for r in launches
                          if r["baseline"] == base and r["mode"] == mode
                          and r["load"] == "hot" and r["workers"] in (8, 18)]
                assert len(ratios) == 4
                print(f"{folder} {mode} vs {base}: {geometric_mean(ratios):.6f}")
        return
    elif args.late:
        for run in RUNS:
            data = read(f"late/{run}.csv", LATE_MODES)
            summarize(data, LATE_MODES, LATE_COMPARISONS, summary, paired, run)
        # Replays of the original suite are a separate check of variation
        # between launches. They contain no destination-last measurements.
        controls = []
        for run in ("previous", "control"):
            filename = f"late/{run}.csv"
            if (ROOT / filename).exists():
                summarize(read(filename), MODES, [], controls, [], run)
        if controls:
            write("late/controls.csv", controls)
        write("late/launches.csv", list(compare_launches(paired)))
        prefix = "late/"
    else:
        if (ROOT / "pilot.csv").exists():
            read("pilot.csv", MODES[:6], range(6))
        summarize(read(), MODES, COMPARISONS, summary, paired)
        prefix = ""
    write(prefix + "summary.csv", summary)
    write(prefix + "paired.csv", paired)


if __name__ == "__main__":
    main()
