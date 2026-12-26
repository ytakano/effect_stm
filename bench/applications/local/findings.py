"""Separate worker scaling, algorithm choice and time spent outside the updates."""
from ..overview import table
from ..report import stats
from .results import HEADLINES, at, fair, fmt, metric, paired


def paired_threads(g):
    successful = {(p["seed"], p["workers"]): p["process_ms"] for p in g["samples"]
                  if p["method"] == "direct" and p["status"] == "ok"}
    return [t/successful[seed, 5] for (seed, n), t in successful.items()
                  if n == 7 and (seed, 5) in successful]


def thread_effect(g):
    comparison = paired_threads(g)
    if not comparison:
        return "—", "—"
    mid, lo, hi = stats(comparison)
    return (f'{fmt(mid,3)} 倍 ({sum(x > 1 for x in comparison)}/{len(comparison)} 勝)',
            f'{fmt(lo,3)}–{fmt(hi,3)}')


def comparisons(series):
    rows = []
    for case in ("radio", "routing"):
        groups = [group for group in series.values() if group["case"] == case]
        label = "無線" if case == "radio" else "配送"
        for workers in (1, 3, 5, 7):
            def wins(method, field):
                lines = [at(g, method, workers) for g in groups]
                complete = [s for s in lines if s[field+"_n"] == s["total"]]
                return f'{sum(s[field] > 1 for s in complete)} / {len(complete)}'
            rows.append([label, workers, wins("direct","kernel_seq_x"), wins("direct","seq_x"),
                         wins("direct","wall_seq_x"), wins("ss-auto","seq_x"), wins("ss-identity","seq_x"),
                         wins("tl2","seq_x")])
    return table(["対象", "スレッド数", "直接・更新", "直接・処理", "直接・全体", "SS 自動・処理", "SS 恒等表・処理", "TL2・処理"], rows)


def comparison_note(series):
    def fastest(g):
        candidates = [(at(g, "direct", n).get("seq_x"), n) for n in (1, 3, 5, 7)]
        if any(r is None for r, _ in candidates):
            return None
        return max(candidates)[1]
    winners = [fastest(series[name]) for name in HEADLINES]
    best = (f"最大条件の直接版は {winners[0]} スレッドで逐次比の中央値が最も高かった。"
            if len(set(winners)) == 1 and winners[0] else "")
    radio = paired_threads(series[HEADLINES[0]])
    comparison = (f"無線で 5 スレッドのほうが短時間だったのは {len(radio)} 組中 {sum(x>1 for x in radio)} 組。"
                  if radio else "")
    return best+comparison


def read_scaling(series):
    keys = ("radio-4-8", "radio-32-8", "radio-4-128", "radio-32-128",
            "routing-tight-8", "routing-tight-128", "routing-loose-8", "routing-loose-128")
    rows = []
    for name in keys:
        group = series[name]
        counters = next(s for s in group["counts"] if s["method"] == "ss-auto")
        parallel = at(group, "ss-auto")
        costs = []
        for method in ("seq", "ss-auto"):
            values = [1000*p["process_ms"]/p["requests"] for p in group["samples"]
                      if p["workers"] == 1 and p["method"] == method and p["status"] == "ok"]
            costs.append(fmt(stats(values)[0], 3))
        rows.append([group["title"], metric(counters,"distinct_words_per_request",1),
                     metric(counters,"read_calls",0), metric(counters,"scanned_per_request",0),
                     *costs, metric(parallel,"speedup"), metric(parallel,"seq_x")])
    comparison = table(["入力", "異なる語", "延べ読取", "走査項目", "逐次 µs", "SS 1 スレッド µs",
                        "SS 7 の 1 スレッド比", "SS 7 の逐次比"], rows)
    return f"""<h3>再読を増やす場合と、異なる読取先を増やす場合</h3>
<p>無線は近隣局数を固定して 4 候補から 32 候補へ増やすと、同じ局をさらに繰り返し読む。
配送は 1 台 8 件から 128 件に増やすと、異なる顧客の参照が増える。
読取先が多いほど SS の 1 スレッド比が高くなっても、逐次 Rust との時間差が広がることがある。</p>
{comparison}
<p class="muted">SS は自動版。左の 3 列は別実行での 1 提案あたりの計数。時間は本測定の処理時間を提案数で割った
1 スレッドでの平均費用を入力ごとに算出し、その中央値を表示した。単位はマイクロ秒。
右の速度比は本測定の処理時間を比較した。候補数や訪問件数を変えると採択率も変わる。</p>"""


def render(series):
    radio = series[HEADLINES[0]]
    worker, methods, scaling, gaps = [], [], [], []
    for name in HEADLINES:
        g = series[name]
        direct, ss = at(g,"direct"), at(g,"ss-auto")
        gaps.append([g["title"], fmt(fair(g, "ss-auto", 7, "seq_x", inverse=True)),
                     fmt(fair(g, "ss-auto", 7, "direct_x", inverse=True)),
                     fmt(fair(g, "ss-auto", 7, "identity_x", inverse=True)),
                     fmt(fair(g, "tl2", 7, "seq_x", inverse=True))])
        scaling.append([g["title"], *[paired(at(g, "direct", p), "seq_x") for p in (1, 3, 5, 7)],
                        *thread_effect(g)])
        worker.append([g["title"], paired(direct,"speedup"), paired(direct,"seq_x"), paired(direct,"wall_seq_x"),
                       metric(direct,"generation_ms",3), metric(direct,"kernel_ms",3), metric(direct,"setup_ms",3)])
        methods.append([g["title"], metric(ss,"process_ms",3), metric(at(g,"ss-cell"),"process_ms",3),
                        metric(at(g,"ss-identity"),"process_ms",3), metric(at(g,"tl2"),"process_ms",3),
                        paired(ss,"cell_x"), paired(ss,"identity_x"),
                        fmt(fair(g, "tl2", 7, "auto_x", inverse=True))])
    setup = table(["入力", "直接 1 スレッド比", "処理の逐次比", "全体の逐次比", "生成 ms", "更新 ms", "起動・終了など ms"], worker)
    scaling = table(["入力", "1 スレッド", "3 スレッド", "5 スレッド", "7 スレッド", "7 ÷ 5", "7 ÷ 5 の Q1–Q3"], scaling)
    methods = table(["入力", "SS 自動 ms", "SS セル別 ms", "SS 恒等表 ms", "TL2 ms",
                     "セル別 ÷ 自動", "恒等表 ÷ 自動", "TL2 ÷ 自動"], methods)
    gaps = table(["入力", "SS 自動 ÷ 逐次", "SS 自動 ÷ 直接", "SS 自動 ÷ 恒等表", "TL2 ÷ 逐次"], gaps)
    conflicts = []
    for case, label in (("radio", "無線"), ("routing", "配送")):
        samples = [p for g in series.values() if g["case"] == case for p in g["samples"]]
        def total(method, key):
            return sum(p.get(key,0) for p in samples if p["method"] == method)
        conflicts.append([label, *[f'{total(m,"conflicts"):,} / {total(m,"attempts"):,}'
                                    for m in ("ss-auto","ss-cell","ss-identity","tl2")]])
    contention = table(["対象", "SS 自動", "SS セル別", "SS 恒等表", "TL2"], conflicts)
    return f"""<section id="findings"><h2>逐次 Rust より速くなる条件</h2>
<p>表は各並列度で逐次 Rust より速くなった条件数と、6 組とも完了した条件数。
同じ入力での速度比の中央値が 1 を超えた場合に数えた。4 種の並列度で入力条件は共通。</p>
{comparisons(series)}
<h3>最大条件で 5 スレッドと 7 スレッドを比べる</h3>
<p>直接版の処理時間を逐次 Rust と比べた。右の 2 列は同じ入力での 7 スレッドの所要時間 ÷ 5 スレッドの所要時間とその四分位。
ここだけは 1 倍を超えると 5 スレッドが速い。勝数も同じ基準で数えた。</p>
{scaling}
<p>{comparison_note(series)}四分位が 1 をまたぐ条件では勝敗が入力によって分かれる。入力や機材を変えたときの最適なスレッド数までは判断できない。
小さい入力では更新区間が短くなっても、起動と終了を含めると差が消える場合がある。</p>
<h3>直接更新と起動・終了の費用</h3>
<p>1 スレッド比は同じ直接版を 1 スレッドから 7 スレッドに増やしたときの速度比。逐次比の対照は通常の配列を使う Rust。
時間の内訳は 7 スレッドの処理時間から取り、起動・終了などは各入力の処理時間から候補生成と更新を引いた値。
各列で中央値を求めるため、合計と処理時間の中央値にはずれが生じる。</p>
{setup}
<h3>候補の計算法と STM の方式</h3>
<p>無線の最大条件で 7 スレッドの直接版を使い、近隣局を一度読んで集計すると
<strong>{metric(at(radio,"direct"),"process_ms",3)} ms</strong>、32 個の候補それぞれで近隣局を走査すると
<strong>{metric(at(radio,"scan"),"process_ms",3)} ms</strong> だった。
候補ごとに走査する直接版の所要時間は、一度だけ読む直接版の {metric(at(radio,"direct"),"scan_x")} 倍。
SS 自動の所要時間は候補ごとに走査する直接版の {fmt(fair(radio,"ss-auto",7,"scan_x",inverse=True))} 倍だった。
DSL の仮書込みと再読、検証、ログ操作もあるため、この差を単一の処理には帰属できない。</p>
<p>すべて 7 スレッドの処理時間で比較した。右の 3 列は SS 自動を分母にした比で、1 倍を超えると自動が速い。
無線の自動とセル別は同じ方式が選択されるため、両者の差は別々の起動で生じたばらつきを含む。</p>
{methods}
<details><summary>7 スレッドの STM には何倍の時間がかかるか</summary>
<p>表は分子の方式に要した処理時間の倍率。大きいほど分子の方式に時間がかかる。逐次 Rust は 1 スレッド。
対ごとの時間の比を計算し直してから中央値を求めた。</p>{gaps}</details>
<details><summary>競合と試行回数を比較する</summary>
<p>本測定の全入力・全並列度を合算した競合回数 / 試行回数。初回も試行に含む。
非改善で見送った候補は競合に数えない。バッチ内では書込先を分離したが、TL2 では共有時計の予約も必要になる。
個々の競合箇所の内訳は記録していない。</p>{contention}</details></section>"""
