"""Verify all HX90 growable measurements and render a seed-paired report."""

import argparse
import csv
import itertools
import json
import re
from html import escape
from pathlib import Path
from statistics import median, quantiles

from stamp_report import STYLE, multiple, number, percent, table

APPS = {"list": "List", "deque": "Deque", "map": "Map", "mixed": "List + Deque"}
MODES = {"growth": "拡張あり", "steady": "定常"}
ENGINES = {"ss": "通常版", "identity": "恒等表", "grouped": "自動推論"}
SERIES = ("throughput", "latency", "diagnostic")
SEEDS = range(1, 7)
COUNTERS = ("cas", "scans", "validations", "management_cas", "management_scans",
            "management_validations")
COUNT = ("calls", "attempts", "conflicts", "additions", "resubmissions", "busy",
         "management_attempts", "management_conflicts", "publication_retries") + COUNTERS


def require(ok, message):
    if not ok:
        raise ValueError(message)


def conditions():
    return itertools.product(APPS, MODES, (1, 7))


def schedule(seed):
    engines = list(ENGINES)
    index = (seed - 1) % 3
    engines = engines[index:] + engines[:index]
    if seed > 3:
        engines.reverse()
    for setting in conditions():
        for series, engine in itertools.product(SERIES, engines):
            yield (*setting, engine, seed, series)


def validate(row, *, minimum_ns=2_000_000_000):
    key = tuple(row[k] for k in ("app", "mode", "workers", "engine", "seed", "series"))
    app, mode, workers, engine, seed, series = key
    require(app in APPS and mode in MODES and engine in ENGINES and series in SERIES, key)
    s = row["stats"]
    require(set(s) == set(COUNT), key)
    for value in [row[k] for k in ("ns", "rounds", "peak_segments", "initial_bytes",
                                   "max_bytes", "segment_bytes", "worker_bytes", "workers", "seed")]:
        require(type(value) is int and value > 0, key)
    require(workers in (1, 7) and seed in SEEDS, key)
    require(all(type(n) is int and n >= 0 for n in s.values()), key)
    require(row["initial_bytes"] + row["segment_bytes"] * row["peak_segments"] <= row["max_bytes"], key)
    grow = mode == "growth"
    require(s["calls"] == row["rounds"] * (1024 if grow else 4096), key)
    require(s["attempts"] - s["conflicts"] == s["calls"] + s["resubmissions"] + s["busy"], key)
    require(s["management_attempts"] >= s["management_conflicts"] + 2 * s["additions"], key)
    require(s["resubmissions"] >= s["additions"] and grow == (s["additions"] > 0), key)
    require(grow or not any(s[k] for k in COUNT if k.startswith("management_") or k in ("busy", "resubmissions")), key)
    if series == "diagnostic":
        require(row["rounds"] == 1 and s["cas"] >= s["calls"] and s["validations"] >= s["calls"], key)
        require(grow == (s["management_cas"] > 0), key)
    else:
        require(row["ns"] >= minimum_ns and not any(s[c] for c in COUNTERS), key)
    if series == "latency":
        require(type(row["p99_ns"]) is int and 0 < row["p99_ns"] <= 2 * row["ns"], key)
    else:
        require(row["p99_ns"] is None, key)
    return key


def load(paths):
    rows = {}
    keys = [k for seed in SEEDS for k in schedule(seed)]
    for path in paths:
        for line in path.read_text(encoding="utf-8").splitlines():
            row = json.loads(line)
            key = validate(row)
            require(len(rows) < len(keys) and keys[len(rows)] == key, f"unexpected row {key}")
            rows[key] = row
    require(len(rows) == len(keys), f"expected {len(keys)} rows, got {len(rows)}")
    return rows


def metrics(rows, condition, engine, seed):
    timing, latency, diagnostic = (rows[(*condition, engine, seed, series)] for series in SERIES)
    s = timing["stats"]
    d = diagnostic["stats"]
    usage = timing["initial_bytes"] + timing["peak_segments"] * timing["segment_bytes"]
    return dict(rate=s["calls"] * 1e9 / timing["ns"], p99_ns=latency["p99_ns"],
                conflicts=s["conflicts"] / s["attempts"], additions=s["additions"] / timing["rounds"],
                busy=s["busy"] / s["calls"], publication_retries=s["publication_retries"], resubmissions=s["resubmissions"] / s["calls"],
                peak_budget_bytes=usage, worker_bytes=timing["worker_bytes"],
                **{c: d[c] / d["calls"] for c in COUNTERS})


def compare(rows):
    for condition in conditions():
        values = {e: [metrics(rows, condition, e, seed) for seed in SEEDS] for e in ENGINES}
        for engine, samples in values.items():
            result = dict(zip(("app", "mode", "workers"), condition), engine=engine)
            for field in samples[0]:
                result[field] = median(v[field] for v in samples)
            for field in ("rate", "p99_ns", "cas", "scans", "validations"):
                ratios = [a[field] / b[field] for a, b in zip(values["grouped"], samples, strict=True)]
                q1, mid, q3 = quantiles(ratios, n=4, method="inclusive")
                result.update({f"grouped_over_{field}{suffix}": value
                               for suffix, value in zip(("_q1", "", "_q3"), (q1, mid, q3))})
            yield result


def chart(rows, mode):
    # Draw the same scale in both panels, including all regressions.
    scale = max(1.5, max(row["grouped_over_rate"] for row in rows.values()) * 1.1)
    unit = 264 / scale
    parts = [f'<figure><h3>{MODES[mode]}</h3><svg viewBox="0 0 430 316" role="img" aria-label="通常版に対する処理率比">',
             f'<path stroke="#526579" stroke-dasharray="4 3" d="M{114+unit} 20v282"/>',
             f'<text x="{114+unit}" y="14" text-anchor="middle">通常版 1.00×</text>']
    for i, (app, workers) in enumerate(itertools.product(APPS, (1, 7))):
        v = rows[app, mode, workers, "ss"]["grouped_over_rate"]
        y = 27 + 35 * i
        color = "#00695c" if v >= 1 else "#aa4923"
        parts.append(f'<text x="107" y="{y+15}" text-anchor="end">{APPS[app]} {workers}人</text>'
                     f'<rect x="114" y="{y}" width="{unit*v:.2f}" height="20" fill="{color}"/>'
                     f'<text x="{120+unit*v:.2f}" y="{y+15}">{v:.3f}×</text>')
    return "".join(parts) + '</svg></figure>'


def report(data, revision, binary):
    rows = {(r["app"], r["mode"], r["workers"], r["engine"]): r for r in data}
    def wins(engine, field, limit):
        return sum(limit(rows[*c, engine]["grouped_over_" + field]) for c in conditions())
    wins_ss = wins("ss", "rate", lambda x: x > 1)
    wins_id = wins("identity", "rate", lambda x: x > 1)
    wins_tail = wins("ss", "p99_ns", lambda x: x < 1)
    sections = []
    for mode, title in MODES.items():
        perf, detail = [], []
        for app, workers in itertools.product(APPS, (1, 7)):
            ss, ident, new = (rows[app, mode, workers, e] for e in ENGINES)
            name = f"{APPS[app]}・{workers}人"
            perf.append([name, number(new["rate"]), number(ss["rate"]), number(ident["rate"]),
                         multiple(ss["grouped_over_rate"]), multiple(ident["grouped_over_rate"]),
                         number(new["p99_ns"]), multiple(ss["grouped_over_p99_ns"], True),
                         multiple(ident["grouped_over_p99_ns"], True)])
            for r in (ss, ident, new):
                detail.append([name, ENGINES[r["engine"]], percent(r["conflicts"]),
                               f'{r["additions"]:.1f}', f'{r["cas"]:.2f}', f'{r["management_cas"]:.2f}',
                               f'{r["validations"]:.1f}', f'{r["scans"]:.1f}',
                               number(r["peak_budget_bytes"]), number(r["worker_bytes"])])
        sections.extend([f'<h2 id="{mode}">{title}</h2>',
                         table(["負荷", "推論 件/秒", "通常版", "恒等表", "対 通常版", "対 恒等表",
                                "推論 p99 ns", "対 通常版", "対 恒等表"], perf),
                         '<details><summary>競合・区画追加・CAS・検証・メモリの内訳</summary>',
                         table(["負荷", "構成", "競合率", "追加/周", "CAS", "管理CAS", "検証", "走査",
                                "ストア B", "作業領域 B/人"], detail), '</details>'])
    return f"""<!doctype html>
<html lang="ja"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>拡張可能な SS-STM の版共有</title><style>{STYLE}</style></head><body><main>
<header><div class="eyebrow">EffectSTM　/　HX90　/　GROWABLE</div>
<h1>動的コンテナでの版共有の効果</h1>
<p>自動推論の処理率は16条件中 <strong>{wins_ss} 条件</strong>で通常の SS-STM を、{wins_id} 条件で同じ実装の恒等表を上回った。
通常版より p99 が短かったのは {wins_tail} 条件。倍率は同じ seed の比を取ってから中央値を求めた。統計的な優位性は判定していない。</p></header>
<nav><a href="#growth">拡張あり</a><a href="#steady">定常</a><a href="#method">測り方</a>
<a href="../bench/ss-stm/version-groups/growable.csv">集計 CSV</a></nav>
<h2>通常の SS-STM に対する処理率</h2>
<div class="charts">{''.join(chart(rows, mode) for mode in MODES)}</div>
<p class="note">緑は処理率が高いか p99 が短い条件。恒等表は改良版で同じ幅の表を参照し、各語の版を独立させた対照。</p>
{''.join(sections)}
<h2 id="method">測り方と比較の範囲</h2>
<p>HX90、HPET と照合した TSC、CPU 2 もしくは CPU 2・4・6・8・10・12・14 で直接実行。4語のレコードを扱う。
拡張ありでは空のストアへ1周1,024件を追加する。定常では先に128件を入れ、計測中に4,096件を交換する。
混在負荷は同じノードプールのリストと両端キューを一度に更新する。各周の返却値と最終状態から全レコードを照合する。</p>
<p>通常版、恒等表、自動推論の全6順列を使い、同じ入力順を3構成に与えた。1周の予熱後、処理率と全件遅延を別々に
各2秒以上測った。処理率は各周の最初の開始から最後の終了までを合計して求める。p99 は上限誤差約3.13%のヒストグラム。
いずれも入力の束縛、区画追加と再投入、応答検査を含む。準備、回収、周ごとの照合は計時外。
負荷ごとに取引内容が異なるため、拡張ありと定常の差から区画追加だけのコストは求められない。</p>
<p>競合率は利用者試行に占める競合の割合。診断は各 seed で別の1周を取り、版ロックの CAS、検証パス、探索と検証の
走査項目数を完了1件当たりで示す。管理 CAS は区画管理取引の分で、区画表の借用操作を含まない。
ストアは最大公開区画数での履歴込み予算、作業領域は Context と Manager の型サイズの和。実スタック高水位は未測定。</p>
<p><a href="../bench/ss-stm/version-groups/growable.jsonl">全864行</a> ・
<a href="../plan/archive/ss_version_groups.md">実装と再現手順</a></p>
<small>実装 {escape(revision)}<br>実行ファイル SHA-256 <code style="overflow-wrap:anywhere">{escape(binary)}</code></small>
</main></body></html>"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("raw", type=Path)
    parser.add_argument("csv", type=Path)
    parser.add_argument("html", type=Path)
    parser.add_argument("revision")
    parser.add_argument("binary")
    args = parser.parse_args()
    require(re.fullmatch("[0-9a-f]{40}", args.revision) and re.fullmatch("[0-9a-f]{64}", args.binary),
            "invalid revision or binary hash")
    data = list(compare(load([args.raw])))
    with args.csv.open("w", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=data[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(data)
    args.html.write_text(report(data, args.revision, args.binary), encoding="utf-8")


if __name__ == "__main__":
    main()
