"""Reproduce empirical distributions from the G3 trajectory JSONL."""
from bisect import bisect_right
from collections import Counter, defaultdict
from csv import DictReader
from math import exp, isclose, log, sqrt
from statistics import mean

from .records import decode, file_hash, require
from .report import write_csv

METRICS = {
    "ones": "意見 1 の人数", "discordant": "異意見間の辺数", "components": "連結成分数",
    "free": "遊離数", "branches": "分岐点数", "depth": "最大深さ", "largest": "最大の木のサイズ",
    "wait": "最初の変化までの時間",
}
RATES = {"social": 7/12, "chain": 3/2, "branch": 5/2}
TITLES = {"social":"意見", "chain":"直鎖", "branch":"分岐"}
SHAPES = {"ring":"環", "star":"星と追加辺", "one":"根 1 個", "many":"根 N/16 個", "small":"手計算例"}


def name(case, size, shape):
    return f"{TITLES[case]} · N={size:,} · {SHAPES[shape]}"


def distances(groups):
    """Exact sup norm on the union of the integer supports."""
    totals = {method: sum(counts.values()) for method, counts in groups.items()}
    require("ss-auto" in groups and all(totals.values()), "missing reference or empty distribution")
    cumulative = Counter()
    gaps = Counter()
    for x in sorted(set().union(*groups.values())):
        cumulative.update({m: v[x] for m, v in groups.items()})
        ref = cumulative["ss-auto"]/totals["ss-auto"]
        for m in groups:
            gaps[m] = max(gaps[m], abs(ref-cumulative[m]/totals[m]))
    return dict(gaps)


def distributions(root, out):
    replay = decode((root/"checks/replay.json").read_text())
    for file in ("manifest.json", "runs.jsonl", "eligibility.json", "summary.csv", "report.html"):
        require(replay["binding"]["artifacts"][file] == file_hash(root/file), "distribution evidence changed")
    require(replay["matched"] == replay["trajectories"] and not replay["mismatches"], "failed replay")
    manifest = decode((root/"manifest.json").read_text())
    with (root/"summary.csv").open() as fp:
        checks = list(DictReader(fp))
    require(len(checks) == manifest["first_metrics"] + manifest["dkw_metrics"], "missing verdict")
    groups = defaultdict(lambda: defaultdict(Counter))
    waits, outcomes = defaultdict(list), defaultdict(Counter)
    seen = Counter()
    with (root/"runs.jsonl").open() as fp:
        for line in fp:
            row = decode(line)
            i = row["group"]
            job = manifest["jobs"][i]
            method, c, n, shape = (job[k] for k in ("method","case","size","shape"))
            require(job["id"] == i and row["method"] == method and
                    job["seed"] + seen[i] == row["seed"] and row["input_hash"] == job["input_hash"],
                    "wrong trajectory")
            seen[i] += 1
            if shape == "small":
                require(row["time"] > 0, "nonpositive holding time")
                waits[c,n,shape,method].append(row["time"])
                outcomes[c,n,shape,method][row["kind"]] += 1
                continue
            for t, observation in zip((1,10,100), row["observations"], strict=True):
                require(observation["time"] == t, "wrong observation time")
                if c != "social":
                    observation["largest"] = max(observation["sizes"])
                metrics = ("ones","discordant","components") if c == "social" else (
                    "free","branches","depth","largest")
                for metric in metrics:
                    groups[c,n,shape,t,metric][method][observation[metric]] += 1
    require([seen[j["id"]] for j in manifest["jobs"]] == [j["samples"] for j in manifest["jobs"]],
            "wrong number of trajectories")
    observed = {k: distances(v) for k,v in groups.items()}
    for check in checks:
        c, n, shape, metric, method = (check[k] for k in ("case","size","shape","metric","method"))
        if shape == "small":
            key = c,int(n),shape,method
            count = (sum(x > 1 for x in waits[key]) if metric == "wait_gt_1"
                     else outcomes[key][metric])
            require(int(check["count"]) == count, "first-event observation differs")
        else:
            diff = observed[c,int(n),shape,int(check["time"]),metric][method]
            err = 2*sqrt(log(4*manifest["dkw_metrics"]/manifest["alpha"])/(2*manifest["samples"]))
            require(isclose(diff, float(check["estimate"]), abs_tol=1e-14)
                    and isclose(min(1, diff+err), float(check["upper"])), "CDF statistic differs")
    first = []
    lines = []
    chart = {}
    for (c,n,s,m), values in waits.items():
        values.sort()
        first.append(dict(case=c, size=n, method=m, trajectories=len(values),
                          mean=mean(values), expected=1/RATES[c], gt_one=sum(v > 1 for v in values)))
        key = name(c,n,s)
        panel = chart.setdefault(key, {}).setdefault("wait", {}).setdefault("0", {})
        panel[m] = [[i/40, bisect_right(values,i/40)/len(values)] for i in range(321)]
        panel["theory"] = [[i/40, 1-exp(-RATES[c]*i/40)] for i in range(321)]
    for key, methods in groups.items():
        c,n,s,t,metric = key
        panel = chart.setdefault(name(c,n,s), {}).setdefault(metric, {}).setdefault(str(t), {})
        for method, counts in methods.items():
            total = sum(counts.values())
            cumulative = 0
            points = []
            for x, count in sorted(counts.items()):
                cumulative += count
                points.append([x,cumulative/total])
                lines.append(dict(case=c, size=n, shape=s, time=t, metric=metric, method=method,
                                  x=x, count=count, trajectories=total, cdf=cumulative/total,
                                  distance_to_ss_auto=observed[key][method]))
            panel[method] = points
    out.mkdir(parents=True, exist_ok=True)
    write_csv(out/"cdf.csv", lines)
    write_csv(out/"waiting.csv", first)
    return dict(chart=chart, metrics=METRICS, first=first, checks=checks,
                trajectories=sum(seen.values()), matched=replay["matched"])
