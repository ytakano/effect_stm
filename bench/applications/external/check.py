"""Validate all scheduled G3 samples and regenerate the distribution report."""

import argparse
from collections import Counter
import csv
import html
import io
import itertools
import json
import math
from pathlib import Path

from scipy.stats import beta

from collect import BLOCK, FIRST_N, INITIAL, LARGE_N, METHODS, groups, sha
from models import Model, TIMES, require


THEORY = {
    "social": ("rewire", "imitate", 1/7, 7/12),
    "chain": ("attach", "detach", 1/3, 1.5),
    "branch": ("attach", "detach", 3/5, 2.5),
}


def exact(k, n, alpha):
    return (0.0 if not k else float(beta.ppf(alpha/2, k, n-k+1)),
            1.0 if k == n else float(beta.ppf(1-alpha/2, k+1, n-k)))


def verdict(lo, hi, target, tolerance):
    if lo >= target - tolerance and hi <= target + tolerance:
        return "pass"
    if hi < target - tolerance or lo > target + tolerance:
        return "mismatch"
    return "inconclusive"


def cdf_difference(a, b):
    require(sum(a.values()) == sum(b.values()) > 0, "unpaired sample counts")
    diffs = (a[k] - b[k] for k in sorted(a.keys() | b.keys()))
    return max(map(abs, itertools.accumulate(diffs))) / sum(a.values())


def design(out, m):
    require((m["version"], m["block"], m["alpha"], m["first_metrics"],
             m["first_tolerance"], m["dkw_tolerance"], m["samples"], m["first_samples"]) ==
            (1, BLOCK, .05, 18, .05, .22, LARGE_N, FIRST_N), "wrong criteria")
    pilots = {}
    for n in (64, 1024):
        path = out / "checks" / f"pilot-{n}.jsonl"
        require(sha(path) == m["pilot_sha256"][path.name], "pilot changed")
        pilots[n] = [json.loads(line) for line in path.read_text().splitlines()]
    expected = []
    for case in THEORY:
        social = case == "social"
        for method in METHODS:
            expected.append((case, 3 if social else 4, "small", int(social), method, FIRST_N))
    selected, excluded = groups(pilots)
    require(excluded == m["excluded"], "exclusion mismatch")
    comparisons = 0
    for c in selected:
        for method in c["methods"]:
            expected.append((c["case"], c["size"], c["shape"], c["prob"], method, LARGE_N))
            comparisons += method != "ss-auto"
    require(3 * comparisons == m["dkw_metrics"], "multiplicity mismatch")
    require(len(expected) == len(m["jobs"]), "missing job")
    for i, (j, spec) in enumerate(zip(m["jobs"], expected, strict=True)):
        require(tuple(j[k] for k in ("case", "size", "shape", "prob", "method", "samples"))
                == spec, "wrong case or method")
        require(j["id"] == i and j["seed"] == 10_000_000 + 100_000 * i
                and j["initial_seed"] == INITIAL, "wrong job or seed")
        model = Model(*spec[:4], INITIAL)
        require(model.input_hash == j["input_hash"], "input mismatch")


def validate_sample(j, row, seed):
    require(row["seed"] == seed, "duplicate or missing seed")
    case, n = j["case"], j["size"]
    if j["shape"] == "small":
        require(row["kind"] in THEORY[case][:2] and math.isfinite(row["time"])
                and row["time"] > 0, "invalid event")
        return
    require([x["time"] for x in row["observations"]] == list(TIMES), "observation times")
    require(isinstance(row["changes"], int) and row["changes"] >= 0, "invalid changes")
    if j["method"] != "ss-auto":
        require(row["tool_nulls"] == 0, "unexpected simulator null events")
    for x in row["observations"]:
        if case == "social":
            require(0 <= x["ones"] <= n and 0 <= x["discordant"] <= n
                    and x["components"] == 1, "illegal fixed graph")
            require((x["ones"] in (0, n)) == (x["discordant"] == 0), "consensus mismatch")
        else:
            roots = 1 if j["shape"] == "one" else n // 16
            require(len(x["sizes"]) == roots and min(x["sizes"]) >= 1 and x["free"] >= 0
                    and sum(x["sizes"]) + x["free"] == n, "unit count mismatch")
            require(0 <= x["depth"] < max(x["sizes"])
                    and 0 <= 2*x["branches"] <= n - roots - x["free"], "invalid forest")
            if case == "chain":
                require(x["depth"] + 1 == max(x["sizes"]) and x["branches"] == 0, "invalid chain")


def samples(out, m):
    folder = out / "checks" / "blocks"
    paths = {f'{j["id"]:02}-{offset:04}.json' for j in m["jobs"]
             for offset in range(0, j["samples"], BLOCK)}
    require(paths == {f.name for f in folder.iterdir()}, "missing or unexpected block")
    for j in m["jobs"]:
        rows = []
        for start in range(0, j["samples"], BLOCK):
            f = folder / f'{j["id"]:02}-{start:04}.json'
            data = json.loads(f.read_text())
            require(data["group"] == j["id"] and data["method"] == j["method"]
                    and data["input_hash"] == j["input_hash"] and len(data["samples"]) == BLOCK
                    and data["first_seed"] == j["seed"] + start, f"mismatched block {f}")
            for i, row in enumerate(data["samples"]):
                validate_sample(j, row, j["seed"] + start + i)
                rows.append(row)
        yield j, rows


def summarize(out, m):
    design(out, m)
    reference = {}
    passed = {}
    table, eligibility, runs = [], [], io.StringIO()
    error = 2 * math.sqrt(math.log(4*m["dkw_metrics"]/m["alpha"]) / (2*m["samples"]))
    for j, rows in samples(out, m):
        case, n, method = j["case"], j["samples"], j["method"]
        key = {k: j[k] for k in ("case", "size", "shape", "prob", "initial_seed", "method")}
        for r in rows:
            record = dict(r, group=j["id"], method=method, input_hash=j["input_hash"])
            print(json.dumps(record, separators=(",", ":"), sort_keys=True, allow_nan=False),
                  file=runs)
        if j["shape"] == "small":
            good, _, p, rate = THEORY[case]
            checks = [(good, sum(r["kind"] == good for r in rows), p),
                      ("wait_gt_1", sum(r["time"] > 1 for r in rows), math.exp(-rate))]
            passed[case, method] = True
            for metric, k, expected in checks:
                lo, hi = exact(k, n, m["alpha"]/m["first_metrics"])
                status = verdict(lo, hi, expected, m["first_tolerance"])
                passed[case, method] &= status == "pass"
                table.append(dict(key, metric=metric, time="", trajectories=n, count=k,
                                  estimate=k/n, lower=lo, upper=hi, theory=expected,
                                  tolerance=m["first_tolerance"], status=status))
        else:
            metric = "ones" if case == "social" else "free"
            eligible = passed[case, method] and passed[case, "ss-auto"]
            for i, t in enumerate(TIMES):
                sample = Counter(r["observations"][i][metric] for r in rows)
                index = (case, j["size"], j["shape"], t)
                if method == "ss-auto":
                    reference[index] = sample
                    continue
                d = cdf_difference(reference[index], sample)
                lo, hi = max(0.0, d-error), min(1.0, d+error)
                status = verdict(lo, hi, 0, m["dkw_tolerance"])
                eligible &= status == "pass"
                table.append(dict(key, metric=metric, time=t, trajectories=n, count="",
                                  estimate=d, lower=lo, upper=hi, theory=0,
                                  tolerance=m["dkw_tolerance"], status=status))
            if eligible and method != "ss-auto":
                eligibility.append(key)
    require(len(table) == m["first_metrics"] + m["dkw_metrics"], "missing metrics")
    return table, eligibility, runs.getvalue()


def report(m, table, eligible):
    rows = []
    for r in table:
        name = f'{r["case"]} {r["shape"]} {r["size"]} / {r["method"]}'
        x = r["estimate"]
        band = f'{r["lower"]:.4f} – {r["upper"]:.4f}'
        rows.append(f'<tr><td>{html.escape(name)}</td><td>{r["metric"]}</td>'
                    f'<td>{r["time"]}</td><td>{r["trajectories"]}</td><td>{r["theory"]:.4f}</td>'
                    f'<td>{x:.4f}</td><td>{band}</td><td>{r["status"]}</td></tr>')
    return f"""<!doctype html><html lang="ja"><meta charset="utf-8"><title>G3 分布照合</title>
<style>body{{font:16px system-ui;max-width:72rem;margin:3em auto;color:#183040}}
td,th{{padding:.4em;text-align:right;border-bottom:1px solid #ccc}}td:first-child{{text-align:left}}
th{{background:#e8f1f8;position:sticky;top:0}}table{{border-collapse:collapse;width:100%}}</style>
<h1>G3 分布照合</h1>
<p>合格指標 {sum(r["status"]=="pass" for r in table)} / {len(table)}。外部比較の参加条件は {len(eligible)} 組。
<a href="summary.csv">CSV</a> ／ <a href="eligibility.json">参加表</a> ／ <a href="manifest.json">固定条件</a></p>
<p>初回の変化は各 4,096 軌道。張り替えまたは結合の確率と待ち時間が 1 を超える確率を
Clopper–Pearson 区間（信頼度 1 − 0.05 / 18）で検査。区間全体が理論値 ±0.05 に入れば合格。
区間が理論値そのものを含むことは求めない。</p>
<p>時刻 1・10・100 は各 1,024 軌道。意見 1 の人数または遊離数について SS-auto と外部の経験累積分布の
最大差 D を推定値とした。両標本の DKW 境界と {m["dkw_metrics"]} 比較の Bonferroni 補正を用い、
上限が 0.22 以下なら合格。他の観測量は <a href="runs.jsonl">軌道記録</a> に保存し、判定には用いない。
社会モデルの性能対象は固定グラフのみ。時刻間の独立性を仮定しない。</p>
<table><thead><tr><th>入力／方式</th><th>指標</th><th>時刻</th><th>軌道数</th>
<th>理論値</th><th>推定値</th><th>区間</th><th>判定</th></tr></thead><tbody>
{''.join(rows)}</tbody></table></html>
"""


def generate(out, verify):
    m = json.loads((out / "manifest.json").read_text())
    table, eligible, records = summarize(out, m)
    s = io.StringIO()
    writer = csv.DictWriter(s, fieldnames=table[0], lineterminator="\n")
    writer.writeheader()
    writer.writerows(table)
    result = dict(eligible=eligible, excluded=m["excluded"], manifest_sha256=sha(out/"manifest.json"))
    contents = {"runs.jsonl": records, "summary.csv": s.getvalue(),
                "report.html": report(m, table, eligible),
                "eligibility.json": json.dumps(result, indent=2, sort_keys=True) + "\n"}
    for name, value in contents.items():
        file = out / name
        if verify:
            require(file.read_bytes() == value.encode(), f"{name} differs from recalculation")
        else:
            with file.open("x") as f:
                f.write(value)
    print(len(table), "metrics", Counter(r["status"] for r in table), len(eligible), "eligible")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("action", choices=["summarize", "verify"])
    p.add_argument("out", type=Path)
    args = p.parse_args()
    generate(args.out, args.action == "verify")
