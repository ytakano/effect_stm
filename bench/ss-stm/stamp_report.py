"""Render the validated, paired SS-STM results as a standalone Japanese report."""

import argparse
import csv
from collections import defaultdict
from html import escape
from pathlib import Path

APPS = {
    "kmeans": ("K-means", "点の割当・集計", ("40 クラスタ", "15 クラスタ")),
    "labyrinth": ("Labyrinth", "配線要求", ("32×32×3・96 経路", "48×48×3・64 経路")),
    "intruder": ("Intruder", "フロー", ("2,048・最大 4 分割", "4,096・最大 16 分割")),
    "vacation": ("Vacation", "予約・取消・在庫変更", ("low", "high")),
}
NAMES = {
    "ss": "SS-STM", "ss-single": "SS 単一キー", "ss-multi": "SS 複数キー",
    "tl2": "TL2", "global": "Global Lock", "mutex": "Mutex", "norec": "NOrec",
    "norec-single": "NOrec 単一キー", "norec-multi": "NOrec 複数キー",
    "2plsf": "2PLSF", "multiverse": "Multiverse", "dctl": "DCTL", "dcotl": "DCOTL",
}
STYLE = """
:root{color-scheme:light;--ink:#182c40;--sub:#495e73;--rule:#d5e0e7;--teal:#00695c;--blue:#355db6;--red:#aa4923}
*{box-sizing:border-box}
body{margin:0;background:#f6f9fa;color:var(--ink);font:16px/1.7 system-ui,sans-serif;font-variant-numeric:tabular-nums}
main{max-width:1160px;margin:auto;padding:32px 3.6vw 80px}
header{border-top:6px solid var(--teal);padding:26px 0 4px}
nav{display:flex;flex-wrap:wrap;gap:1.2em;border-block:1px solid var(--rule);padding:.7em 0}
a{color:var(--teal);text-underline-offset:.24em}
h1,h2,h3{line-height:1.4;letter-spacing:-.025em}
h1{font-size:clamp(1.8rem,4vw,2.85rem);margin:.25em 0}
h2{margin:2em 0 .4em;font-size:1.6rem}
h3{font-size:1.08rem}
small,.note,figcaption{font-size:.88rem;color:var(--sub)}
.eyebrow{font-size:.8rem;font-weight:bold;color:var(--teal);letter-spacing:.12em}
.scroller{overflow-x:auto;margin:1em 0}
table{border-collapse:collapse;width:100%;background:white;font-size:.87em;white-space:nowrap}
th,td{padding:.57em .73em;text-align:right;border-bottom:1px solid var(--rule)}
th{color:var(--sub);background:#eaf0f4}
th:first-child,td:first-child{text-align:left}
tbody tr:hover{background:#edf8f5}
strong,.pos{color:var(--teal)}
.neg{color:var(--red)}
.pos,.neg{font-weight:650}
.charts{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,350px),1fr));gap:20px}
figure{margin:0;background:white;padding:16px 18px;border:1px solid var(--rule)}
figure h3{margin:0}svg{display:block;width:100%;font-size:12px;fill:var(--sub)}
details{border-bottom:1px solid var(--rule);padding:.6em 0}
summary{cursor:pointer;font-weight:600}
.tag{color:white;background:var(--teal);border-radius:4px;padding:.3em .6em;font-size:.75em;vertical-align:middle}
.fallback{background:#526579}
@media print{main{padding:0}figure,table{break-inside:avoid}details{display:none}.scroller{overflow:visible}table{font-size:.65em}}
"""


def load(path):
    data = defaultdict(dict)
    with path.open(encoding="utf-8") as stream:
        for row in csv.DictReader(stream):
            app = row["app"]
            key = app, int(row["variant"]), int(row["workers"]), row["series"]
            engine = row["reference"]
            if engine in data[key] or engine not in NAMES:
                raise ValueError("duplicate or unknown engine")
            data[key][engine] = {k: float(v) if v else None for k, v in row.items()
                                 if k not in ("app", "series", "actual_backend", "reference")}
    if len(data) != 48 or sum(map(len, data.values())) != 464:
        raise ValueError("missing measurements")
    return data


def table(head, body):
    titles = "".join(f'<th scope="col">{t}</th>' for t in head)
    content = "".join("<tr>" + "".join(f"<td>{v}</td>" for v in line) + "</tr>" for line in body)
    return f'<div class="scroller"><table><thead><tr>{titles}</tr></thead><tbody>{content}</tbody></table></div>'


def number(x):
    return "—" if x is None else f"{x:,.0f}"


def percent(x):
    return "—" if x is None else f"{x:.2%}"


def multiple(r, lower=False):
    if r is None:
        return "—"
    kind = "pos" if (r < 1 if lower else r > 1) else "neg" if r != 1 else ""
    return f'<span class="{kind}">{r:.3f}×</span>'


def fastest(group):
    return max((k for k in group if k != "mutex"), key=lambda k: group[k]["old_rate"])


def chart(data, app, variant):
    groups = [data[app, variant, w, "throughput"] for w in (1, 3, 5, 7)]
    series = [
        ("今回", "#00695c", [g["ss"]["new_rate"] for g in groups]),
        ("旧 SS", "#355db6", [g["ss"]["old_rate"] for g in groups]),
        ("旧 Mutex", "#aa4923", [g["mutex"]["old_rate"] for g in groups]),
    ]
    top = max(max(values) for _, _, values in series)
    scale = 1e6 if top >= 1e6 else 1e3
    x = [67, 163, 259, 355]
    y = lambda v: 198 - 150 * v / top
    elements = []
    for n in (0, .25, .5, .75, 1):
        h = y(n * top)
        elements.append(f'<path d="M60 {h}H371" stroke="#dce4e8"/><text x="52" y="{h+4}" text-anchor="end">{n*top/scale:.2f}</text>')
    for i, w in enumerate((1, 3, 5, 7)):
        elements.append(f'<text x="{x[i]}" y="220" text-anchor="middle">{w}人</text>')
    for index, (label, color, values) in enumerate(series):
        loc = 48 + index * 107
        elements.append(f'<text x="{loc}" y="20" fill="{color}" font-weight="bold">● {label}</text>')
        points = " ".join(f"{a},{y(b)}" for a, b in zip(x, values))
        line = ' stroke-dasharray="5 4"' if index else ""
        elements.append(f'<polyline points="{points}" fill="none" stroke="{color}" stroke-width="2.5"{line}/>')
        for a, b in zip(x, values):
            elements.append(f'<circle cx="{a}" cy="{y(b)}" r="3.8" fill="{color}"><title>{label} {number(b)} 件/秒</title></circle>')
    name, unit, variants = APPS[app]
    title = f'{name} 入力{variant}・{variants[variant]}'
    return (f'<figure><h3>{title}</h3><svg role="img" aria-label="{title}の処理率" viewBox="0 0 395 235">'
            + "".join(elements) + f'</svg><figcaption>{unit} ／ {"百万" if scale == 1e6 else "千"}件毎秒</figcaption></figure>')


def overview(data):
    body = []
    for app, (name, _, _) in APPS.items():
        for variant in (0, 1):
            g = data[app, variant, 7, "throughput"]
            ss, best = g["ss"], fastest(g)
            body.append([f'<a href="#{app}">{name} {variant}</a>', number(ss["new_rate"]),
                         number(ss["old_rate"]), multiple(ss["ratio_rate"]), NAMES[best],
                         number(g[best]["old_rate"]), multiple(g[best]["ratio_rate"]),
                         multiple(g["mutex"]["ratio_rate"]), f'{int(ss["rate_rank"])} / {len(g)+1}'])
    return table(["アプリ・入力", "今回", "旧 SS", "対 旧 SS", "旧 STM 首位", "首位の処理率",
                  "対 首位", "対 Mutex", "順位"], body)


def section(data, app):
    name, unit, inputs = APPS[app]
    fallback = app in ("intruder", "vacation")
    tag = '<span class="tag fallback">セル別へ切替</span>' if fallback else '<span class="tag">自動推論</span>'
    description = {
        "kmeans": "各クラスタの件数と16座標を1版で保護する。40群・680語。1点の寄与では所属タグも更新するため、競合のない試験で CAS は18回から2回に減った。1周の初期化は2,731取引から2,091取引になった。",
        "labyrinth": "候補経路の8語を1版で保護する。378群・3,024語。候補の格納は1ブロックにつき CAS 1回。格子はセル別で、最大216語を1取引で検査して確定する。1周の初期化は3,248取引から602取引になった。",
        "intruder": "断片の内容に応じて各語を独立に書き込む。既存の明示レイアウトを使って通常の SS-STM を再測定した。旧 SS との差は測定時点やビルドの違いを含む。",
        "vacation": "予約と取消では在庫を総数とは独立に更新する。既存の明示レイアウトを使って通常の SS-STM を再測定した。旧 SS との差は測定時点やビルドの違いを含む。",
    }
    parts = [f'<section id="{app}"><h2>{name}　{tag}</h2><p>{description[app]}</p>',
             '<div class="charts">' + "".join(chart(data, app, i) for i in (0, 1)) + '</div>']
    body, latency, extra = [], [], []
    for variant in (0, 1):
        for workers in (1, 3, 5, 7):
            group = data[app, variant, workers, "throughput"]
            ss = group["ss"]
            label = f"入力{variant}・{workers}人"
            body.append([label, number(ss["new_rate"]), multiple(ss["ratio_rate"]),
                         multiple(ss["ratio_completed_round_rate"]),
                         percent(ss["new_reset_fraction"]), percent(ss["old_reset_fraction"]),
                         number(ss["new_success_rate"]), percent(ss["new_conflict_fraction"]),
                         percent(ss["new_limit_fraction"]), f'{ss["new_jain"]:.3f}'])
            refs = []
            for ref, item in sorted(group.items(), key=lambda pair: -pair[1]["old_rate"]):
                refs.append([NAMES[ref], number(item["old_rate"]), number(item["old_success_rate"]),
                             percent(item["old_conflict_fraction"]), multiple(item["ratio_rate"]),
                             multiple(item["ratio_success_rate"])])
            extra.append(f'<details><summary>{label}　今回 {number(ss["new_rate"])} 件/秒</summary>'
                         + table(["過去の方式", "件/秒", "成功/秒", "競合率", "今回 / 過去", "成功/秒の比"], refs)
                         + '</details>')
            if variant:
                entry = data[app, variant, workers, "latency"]["ss"]
                latency.append([f"{workers}人", number(entry["new_all_n"]), number(entry["new_all_p99_ns"]),
                                number(entry["old_all_p99_ns"]), multiple(entry["ratio_all_p99_ns"], True),
                                number(entry["new_committed_p99_ns"]), number(entry["old_committed_p99_ns"])])
    parts.extend([
        '<h3>一括計時</h3>',
        table(["入力・人数", "今回 件/秒", "対 旧 SS", "復元除外比", "復元割合", "旧 SS 復元", "成功/秒",
               "競合率", "上限到達率", "Jain 指数"], body),
        '<p class="note">復元除外比は、復元を除く完了周の処理率を旧 SS と比べた値。復元割合はワーカー0の計測区間に占める復元時間。</p>',
        '<h3>入力1の取引呼び出し遅延</h3>',
        table(["人数", "標本数", "今回 p99 (ns)", "旧 SS p99 (ns)", "対 旧 SS", "今回 成功 p99", "旧 SS 成功 p99"], latency),
        '<h3>過去の全方式との比較</h3>' + "".join(extra), '</section>'])
    return "".join(parts)


def render(data, old_revision, new_revision):
    main = [g for (app, _, _, series), g in data.items()
            if app in ("labyrinth", "kmeans") and series == "throughput"]
    wins = sum(g["ss"]["ratio_rate"] > 1 for g in main)
    leads = sum(g[fastest(g)]["ratio_rate"] > 1 for g in main)
    mutex = sum(g["mutex"]["ratio_rate"] > 1 for g in main)
    links = "".join(f'<a href="#{app}">{info[0]}</a>' for app, info in APPS.items())
    return f"""<!doctype html>
<html lang="ja"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>SS-STM の版共有と STAMP 4 アプリの処理率</title><style>{STYLE}</style></head>
<body><main>
<header><div class="eyebrow">EffectSTM　/　ISSUE 42　/　HX90</div>
<h1>SS-STM の版共有と STAMP 4 アプリの処理率</h1>
<p>版を共有した K-means と Labyrinth の16条件のうち、処理率比が旧 SS-STM を上回ったのは
<strong>{wins} 条件</strong>。過去の STM 首位を上回ったのは {leads} 条件、単一 Mutex を上回ったのは {mutex} 条件だった。</p>
<p>Intruder と Vacation はセル別の通常版を使用した。4アプリの処理単位は異なるため、順位は同一アプリ・入力・人数で求めた。</p></header>
<nav><a href="#seven">7人での比較</a>{links}<a href="#method">測定条件</a></nav>
<h2 id="seven">7ワーカーでの処理率</h2>
<p>処理率は初期状態の復元を含む件数毎秒。順位は今回を含めた処理率の中央値の順。旧 STM 首位は委譲ありの構成も含む。</p>
{overview(data)}
<p class="note">倍率は同じ seed ごとの比の中央値。表の中央値どうしの割り算とは異なる。緑は処理率が高い場合、または遅延が短い場合を示す。小差について統計的な優位性を判定していない。</p>
{''.join(section(data, app) for app in APPS)}
<section id="method"><h2>測定条件と比較の限界</h2>
<p>AMD Ryzen 9 5900HX、3.2 GHz 固定、SMT 無効、制御 CPU 0、測定 CPU 2・4・6・8・10・12・14。
1・3・5・7 ワーカーで1行2秒、予備 101・102 を除き本番 seed 1〜6 を等重みで集計した。
同じ入力を使う反復も含む。64ビットの版、SeqCst、1呼び出し最大8試行。TSC を HPET に基づく独立時計と照合した。</p>
<p>今回は一括計時256行、入力1の全件計時128行、計時影響72行の計456行を測定。過去の4,648行は保存記録を再検証した。
一括計時の分子は業務完了件数で、予約不成立や経路なしも含む。成功毎秒は業務成功だけを数える。
p99 は入力1の個別の取引呼び出しを全件計時したヒストグラムから推定した。再投入を含む業務全体の遅延は測っていない。</p>
<p>新旧は別時点の測定で、同じ seed と入力ハッシュで対応付けた。自動推論を使った2本では共有 DSL への移植により、
リセットの単位と呼び出し経路も変化した。K-means は上限を確認した2座標をまとめて64ビット加算し、
Labyrinth は候補の組から格子番号とマスクを抽出する。復元除外比にもこれらの変更は含まれる。版共有だけによる速度差は分離できない。</p>
<p><a href="../bench/ss-stm/version-groups/comparison.csv">全464比較の CSV</a> に四分位点、標本数、同一 seed の比、成功率と遅延を収録した。
<a href="../bench/stamp/README.md">再現手順</a></p>
<small>過去 <code>{escape(old_revision)}</code> ／ 今回 <code>{escape(new_revision)}</code></small></section>
</main></body></html>"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("historical_revision")
    parser.add_argument("current_revision")
    args = parser.parse_args()
    args.output.write_text(render(load(args.csv), args.historical_revision, args.current_revision), encoding="utf-8")


if __name__ == "__main__":
    main()
