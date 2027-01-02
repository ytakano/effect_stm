"""Pair completed default-groups measurements by seed and render a local report."""

import argparse
import csv
from html import escape
from itertools import islice
import json
from pathlib import Path
from statistics import median, quantiles

from growable_report import ENGINES, SEEDS, SERIES, compare, load, require
from run_defaults import APPS, batches, validate
from stamp_report import STYLE, multiple, number, percent, table


def parse(lines):
    stream = iter(lines)
    rows = {}
    for key in batches():
        group = [json.loads(line) for line in islice(stream, 9)]
        validate(group, key)
        for r in group:
            rows[(*key, r["engine"], r["series"])] = r
    require(next(stream, None) is None, "extra data")
    return rows


def metrics(rows, app, workers, seed, engine):
    speed, latency, diagnostic = (rows[app, workers, seed, engine, s] for s in SERIES)
    s = speed["stats"]
    d = diagnostic["stats"]
    n = s["calls"]
    active = [c / t for c, t in zip(speed["worker_calls"], speed["worker_ns"], strict=True)]
    p50, p95, p99 = latency["percentiles"]
    # A wait call only returns the last role. Append reports each handoff,
    # including the attempt that requested another segment.
    submissions = n + s["failures"] + s["waiter_full"] + (s["resubmissions"] if "append" in app else 0)
    return dict(rate=n * 1e9 / speed["ns"], p50_ns=p50, p95_ns=p95, p99_ns=p99,
                conflicts=s["conflicts"] / s["attempts"], attempts=s["attempts"] / n,
                waiter_full=s["waiter_full"] / n, limit_per_call=s["failures"] / n, waits=s["waits"] / n, wakes=s["wakes"] / n,
                resubmissions=s["resubmissions"] / n, member_rate=s["members"] / submissions,
                leaders=s["leaders"] / n, served=s["served"] / n, additions=s["additions"] / speed["rounds"],
                management_attempts=s["management_attempts"] / n,
                management_conflicts=s["management_conflicts"] / n,
                fairness=sum(active)**2 / (workers * sum(x*x for x in active)),
                **{k: d[k] / d["calls"] if not app.startswith("service-") else None
                   for k in ("cas", "scans", "validations")})


def paired(result, name, a, b):
    q1, mid, q3 = quantiles([x/y for x, y in zip(a, b, strict=True)], n=4, method="inclusive")
    result.update({name + "_q1": q1, name: mid, name + "_q3": q3})


def summaries(rows):
    for app, n in APPS.items():
        for workers in (n, 7):
            v = {e: [metrics(rows, app, workers, seed, e) for seed in SEEDS] for e in ENGINES}
            for e, samples in v.items():
                result = dict(app=app, workers=workers, engine=e)
                for k, field in samples[0].items():
                    result[k] = median(s[k] for s in samples) if field is not None else None
                for k in ("rate", "p99_ns"):
                    paired(result, "grouped_over_" + k, [s[k] for s in v["grouped"]], [s[k] for s in samples])
                yield result


def read_csv(path):
    with path.open(encoding="utf8") as f:
        return list(csv.DictReader(f))


def write_csv(path, rows):
    with path.open("w", encoding="utf8", newline="") as f:
        writer = csv.DictWriter(f, list(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def growth(before, after):
    data = list(compare(after))
    prev = {(r["app"], r["mode"], r["workers"], r["engine"]): r for r in compare(before)}
    for r in data:
        app, mode, workers, engine = (r[k] for k in ("app", "mode", "workers", "engine"))
        old = prev[app, mode, workers, engine]
        r["previous_grouped_over_rate"] = old["grouped_over_rate"]
        r["previous_rate"] = old["rate"]
        for field in ("rate", "p99_ns"):
            def values(source):
                from growable_report import metrics as grow_metrics
                return [grow_metrics(source, (app, mode, workers), engine, seed)[field] for seed in SEEDS]
            paired(r, "after_over_" + field, values(after), values(before))
    return data


LABELS = dict(head="先頭語", tail="末尾語", full="全17語", read100="読取100%", read95="読取95%",
              read50="読取50%", update2="2語更新", update4="4語更新", update8="8語更新",
              update17="17語更新", spread="4語分散", fallback="共有なし")
LABELS.update({"direct-hot": "集中・直接", "delegate-hot": "集中・委譲",
               "direct-spread": "分散・直接", "delegate-spread": "分散・委譲",
               "wait": "同期待機", "async": "非同期待機", "wait-delegate": "同期待機＋委譲",
               "async-delegate": "非同期待機＋委譲", "append": "拡張・直接", "append-delegate": "拡張・委譲"})


def performance(data, prefix):
    index = {(r["app"], r["workers"], r["engine"]): r for r in data}
    rates, detail = [], []
    for app, n in APPS.items():
        if not app.startswith(prefix + "-"):
            continue
        for w in (n, 7):
            name = LABELS[app[len(prefix)+1:]] + f"・{w}"
            ss, ident, grouped = (index[app, w, e] for e in ENGINES)
            rates.append([name, number(grouped["rate"]), multiple(ss["grouped_over_rate"]),
                          multiple(ident["grouped_over_rate"]), *(number(grouped[f"p{p}_ns"]) for p in (50, 95, 99)),
                          multiple(ss["grouped_over_p99_ns"], True)])
            for r in (ss, ident, grouped):
                details = ["waits", "member_rate", "served"] if n == 2 else ["cas", "scans", "validations"]
                detail.append([name, ENGINES[r["engine"]], number(r["rate"]), percent(r["conflicts"]),
                               *[f"{r[k]:.4f}" for k in ("limit_per_call", *details, "fairness")]])
    extra = ["待機/件", "委譲率", "担当/件"] if prefix.startswith("service") else ["CAS", "走査", "検証"]
    return (table(["負荷・人数", "既定 件/秒", "通常比", "恒等表比", "p50 ns", "p95 ns", "p99 ns", "p99 通常比"], rates)
            + "<details><summary>構成別の処理率・競合・公平性</summary>"
            + table(["負荷・人数", "構成", "件/秒", "競合率", "上限/件", *extra, "Jain"], detail) + "</details>")


def chart(rows, mode):
    items = [r for r in rows if r["mode"] == mode and r["engine"] == "ss"]
    scale = max(1.3, max(max(r["grouped_over_rate"], r["previous_grouped_over_rate"]) for r in rows
                         if r["engine"] == "ss" and r["workers"] == 1)) * 1.15
    unit = 235 / scale
    title = "拡張あり" if mode == "growth" else "定常"
    out = [f'<figure><h3>{title}</h3><svg viewBox="0 0 410 235" role="img" aria-label="1ワーカーの通常版比">'
           f'<path d="M{115+unit} 20v208" stroke="#58728a" stroke-dasharray="4 3"/>'
           f'<text x="{115+unit}" y="14" text-anchor="middle">通常版 1.00×</text>']
    for j, r in enumerate(x for x in items if x["workers"] == 1):
        y = 27 + 53 * j
        name = "List + Deque" if r["app"] == "mixed" else r["app"].title()
        out.append(f'<text x="104" y="{y+23}" text-anchor="end">{name}</text>')
        for key, color in (("previous_grouped_over_rate", "#71829d"), ("grouped_over_rate", "#00695c")):
            v = r[key]
            out.append(f'<rect x="115" y="{y}" height="17" width="{unit*v}" fill="{color}"/>'
                       f'<text x="{120+unit*v}" y="{y+13}">{v:.3f}×</text>')
            y += 19
    return "".join(out) + "</svg></figure>"


def report(data, grow, folder, revision):
    growth_rows = []
    for s, i, g in zip(grow[::3], grow[1::3], grow[2::3], strict=True):
        a = dict(list="List", deque="Deque", map="Map", mixed="混在")[s["app"]]
        name = a + (" 拡張" if s["mode"] == "growth" else " 定常") + f"・{s['workers']}"
        growth_rows.append([name, number(g["rate"]), multiple(s["previous_grouped_over_rate"]),
                            multiple(s["grouped_over_rate"]), multiple(i["grouped_over_rate"]),
                            multiple(g["after_over_rate"]), multiple(s["grouped_over_p99_ns"], True)])
    modes = {"off": "機能なし", "opt-out": "個別無効", "default": "既定"}
    stacks = read_csv(folder / "resources.csv")
    builds = read_csv(folder / "compile.csv")
    system = []
    for r in stacks:
        system.append([modes[r["mode"]], r["kind"], *(number(int(r[k])) for k in
                      ("text", "rodata", "data", "bss", "store", "context", "stack_second_append", "stack_submit"))])
    build_table = table(["構成", "クリーン 秒", "DSL変更 秒"], [
        [modes[r["mode"]], *[" / ".join(f'{int(r[f"{k}_ns_{v}"])/1e9:.3f}' for v in ("min", "median", "max"))
                            for k in ("clean", "edit")]] for r in builds])
    links = "　".join(f'<a href="../bench/ss-stm/version-groups/defaults/{f}.csv">{title}</a>'
                     for f, title in (("summary", "読取・更新・サービス"), ("growth", "拡張"), ("publication", "内部処理"),
                                      ("resources", "資源"), ("builds", "ビルド")))
    targets = [r for r in grow if r["engine"] == "ss" and r["workers"] == 1 and r["mode"] == "growth"]
    hits = sum(r["grouped_over_rate"] >= .95 for r in targets)
    wins = sum(r["grouped_over_rate"] > 1 for r in data if r["engine"] == "ss")
    return f"""<!doctype html>
<html lang="ja"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>SS-STM 版共有の既定化</title><style>{STYLE}</style></head><body><main>
<header><div class="eyebrow">EffectSTM　/　HX90　/　SS-STM</div>
<h1>版共有を既定にしたときの性能と費用</h1>
<p>1ワーカーの拡張時に、処理率が通常版の0.95倍以上という目標を満たしたのは <strong>{hits} / 4 負荷</strong>。
別途測ったセル操作とサービスでは全{len(data)//3}条件中{wins}条件で処理率が通常版を上回った。統計的有意性は判定していない。</p>
<p><a href="../bench/ss-stm/defaults.md">無効化を検討する条件と測定の詳細</a></p>
</header><nav><a href="#growth">拡張</a><a href="#cells">読取と更新</a><a href="#services">待機と委譲</a>
<a href="#resources">資源</a><a href="#method">測定条件</a></nav>
<h2 id="growth">区画追加を含む実アプリケーション操作</h2>
<p>1ワーカー時の処理率を各時点の通常版と比較した。上段の灰色は最適化前、下段の緑は最適化後。</p>
<div class="charts">{chart(grow, "growth")}{chart(grow, "steady")}</div>
<p class="note">拡張は空のストアへの追加、定常は初期投入後の交換。混在では List と Deque を同時に更新する。
表の前後比は自動推論同士の処理率比。緑字は処理率が高いか、p99 が短い条件を示す。</p>
{table(["負荷・人数","既定 件/秒","以前の通常比","通常比","恒等表比","前後比","p99 通常比"],growth_rows)}
<h2 id="cells">読取と更新</h2>
<p>推論した配置でセルのアクセス費用を調べた。先頭・末尾・全語は17語、比率を変えた混合負荷と分散は4語。
区画は確保済みで、表登録・動的な借用・コンテナ探索を除く。カーネルでは両配置に同じ再試行時の待機を適用した。</p>
<h3>固定長</h3>{performance(data,"fixed")}
<h3>区画内のレコード</h3>{performance(data,"node")}
<h2 id="services">生成した取引での待機と委譲</h2>
<p>各人の件数を固定し、成功までの再投入を含めた。各試行枠は最大8回、待機後の再投入は最大8,192回。
待機枠の取得競合では未確定の要求を再投入し、件数を CSV に別記した。公開 API の既定上限とは異なる。委譲率は観測できた役割のうち Member の割合で、待機後は最後の役割だけが分かる。
担当は観測できたリーダーが処理した他者の要求数。委譲を設定しても実際に発生しない場合がある。</p>
<h3>固定長</h3>{performance(data,"service-fixed")}
<h3>拡張ストア</h3>{performance(data,"service-grow")}
<h2 id="resources">実行ファイルと作業領域</h2>
<p>単位はバイト。スタックは GDB で変更を観測した範囲で、更新は2件目の追加、委譲は単独での投入。
ストアは型のサイズであり、区画の確保分は別に資源 CSV に示した。</p>
{table(["構成","例","text","rodata","data","bss","ストア","Context","更新スタック","委譲スタック"],system)}
<h3>ビルド時間</h3><p>2種類の利用例を一緒にビルドした。5回の最小値、中央値、最大値の順。</p>{build_table}
<h2 id="method">測定条件とデータ</h2>
<p>HX90 で CPU を固定し、HPET と TSC を照合した。処理率と要求遅延を別々に各2秒以上測定。
通常版はセル別の SS-STM、恒等表は同じ改良版で各語の版を独立させた対照。倍率は同一 seed の比を6組作ってから中央値を求めた。
CAS・検証・走査は別の診断実行で測定した完了1件当たりの回数。上限は試行枠を使い切った回数を完了件数で割った値。
Jain 指数は各人の稼働時間当たり完了件数に基づく。</p>
<p>{links}</p><p><a href="../bench/ss-stm/defaults.md">結果の解釈・再現手順</a>　<a href="../plan/archive/ss_version_groups.md">実装・計算量</a>　<a href="user/shared.md">既定と無効化の使い方</a></p>
<small>実装 {escape(revision)}</small></main></body></html>"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("html", type=Path)
    args = parser.parse_args()
    p = args.folder
    with (p / "accepted.jsonl").open() as stream:
        data = list(summaries(parse(stream)))
    grow = growth(load([p / "before.jsonl"]), load([p / "after.jsonl"]))
    write_csv(p / "summary.csv", data)
    write_csv(p / "growth.csv", grow)
    revision = json.loads((p / "binding.json").read_text())["revision"]
    args.html.write_text(report(data, grow, p, revision), encoding="utf8")


if __name__ == "__main__":
    main()
