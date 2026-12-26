"""Tables for the fixed HX90 campaign and the two follow-up experiments."""
from collections import Counter
from html import escape
from statistics import median

from .cdf import name
from .overview import condition, table
from .records import decode, require
from .runner import ROOT


def number(x, digits=3):
    if x is None:
        return "—"
    if isinstance(x, str):
        return x
    if x == 0:
        return "0"
    if abs(x) >= 1000:
        return f"{x:,.0f}"
    return f"{x:,.{digits}g}"


def ratio(d, field="wall_ms"):
    prefix = field+"_"
    n = d[prefix+"pairs"]
    if not n:
        return "— (0 対)"
    q = [number(d[prefix+k]) for k in ("ratio","q1","q3")]
    return f"{q[0]} [{q[1]}, {q[2]}] · {n} 対"


def select(rows, **conditions):
    return [d for d in rows if all(d.get(k) == v for k,v in conditions.items())]


def one(rows, **conditions):
    found = select(rows, **conditions)
    require(len(found) == 1, f"{conditions}: expected one observation, got {len(found)}")
    return found[0]


def comparable(d, method):
    return dict(case=d["case"], size=d["size"], shape=d["shape"], prob=d["prob"],
                clock=d["clock"], distribution=d["distribution"], method=method,
                workers=d["workers"], copies=d["copies"])


def distribution(result):
    cdf = result["cdf"]
    larger = [d for d in cdf["checks"] if d["time"]]
    small = [d for d in cdf["checks"] if not d["time"]]
    require(all(d["status"] == "pass" for d in cdf["checks"]), "reconsider external admission")
    body = []
    for d in cdf["first"]:
        checks = select(small,case=d["case"],method=d["method"])
        event, wait = checks
        label = name(d["case"],d["size"],"small").split(" · ")[0]
        interval = f'{float(event["estimate"]):.4f} [{float(event["lower"]):.4f}, {float(event["upper"]):.4f}]'
        body.append([label,d["method"],number(float(event["theory"]),4),interval,
                     number(float(wait["estimate"]),4),number(d["mean"],5),number(d["expected"],5)])
    return f"""<p>3〜6 頂点の内部列挙では 96 条件を検算した。外部比較には独立に実行した
{cdf["trajectories"]:,} 軌道を用いた。このうち内部版 {cdf["matched"]:,} 軌道は測定用バイナリでも全件再現した。
小入力では最初の変化が張り替えまたは結合になる確率と、時刻 1 まで変化しない確率を検査した。</p>
<details><summary>最初の変化と待ち時間　各 4,096 軌道</summary>
<p>この表の角括弧は多重性を調整した両側二項正確信頼区間（信頼度 1 − 0.05/18）。</p>
{table(["入力","方式","理論確率","初回の変化の比率と区間","待ち時間 > 1","平均待ち時間","理論平均"],body)}</details>
<p>小入力の {len(small)} 指標はすべて区間全体が理論値の ±0.05 以内だった。大規模の {len(larger)} 比較では
累積分布の差の最大値は {max(float(d["estimate"]) for d in larger):.6f}、同時信頼上限の最大値は
{max(float(d["upper"]) for d in larger):.6f}。参加判定を通った 15 組で性能を比較した。</p>
<p class="note">初回の張り替えは SS 自動で 517/4,096。区間 [0.111161, 0.142442] は 1/7 をわずかに下回った。
独立した実装で 4,096 件の結果を再現した。別 seed による探索的な 262,144 軌道では 37,440 回（14.282%）で、元の判定に合算していない。</p>"""


def mesh_tables(result):
    app = result["sets"]["full","remesh"]
    app_summary = table(["方式","完了","全体 ms","反転工程 ms","入力変換 ms","出力変換 ms","RSS MiB","最小角 °","角度 p05 °"],
                        [[method, f'{d["ok"]}/{d["planned"]}', number(d["wall_ms"]),number(d["swap_ms"]),
                          number(d["convert_in_ns"]/1e6) if d["convert_in_ns"] is not None else "—",
                          number(d["convert_out_ns"]/1e6) if d["convert_out_ns"] is not None else "—",
                          number(d["rss_mib"]),number(d["min_angle"]),number(d["p05"])]
                         for method in ("upstream","ss-auto","ss-cell") for d in [one(app,method=method)]])
    mesh = result["sets"]["full","honeycomb"]
    mesh_rows = []
    h2 = select(result["pairs"],case="h2",control="upstream")
    for d in h2:
        if d["workers"] not in (1,7):
            continue
        current, base = [one(mesh, **comparable(d, m)) for m in ("ss-auto","upstream")]
        mesh_rows.append([condition(d).split(" (")[0],d["workers"],f'{base["ok"]}/6',f'{current["ok"]}/6',
                          number(base["wall_ms"]),number(current["wall_ms"]),ratio(d),
                          number(base["observed_rss_mib"]),number(current["observed_rss_mib"])])
    quality = table(["入力","人","上流達成","SS 達成","上流 ms","SS ms","上流 ÷ SS","上流観測 MiB","SS 観測 MiB"],
                    mesh_rows)
    fixed = []
    for dist in ("uniform","hot","disjoint"):
        for method in ("seq","fast","ss-auto","ss-cell","ss-identity","tl2","norec","mutex"):
            for workers in ((1,) if method=="seq" else (1,7)):
                d=one(mesh,case="h1",size=512,shape="jitter",workers=workers,method=method,distribution=dist)
                fixed.append([dist,method,workers,f'{d["ok"]}/6',number(d["wall_ms"]),number(d["changes_s"]),
                              number(d["rejection_pct"]),number(d["retry_limits"]),number(d["conflicts"]),
                              number(d["rss_mib"])])
    h1 = table(["候補列","方式","人","上限なし","全体 ms","成功反転 / 秒","拒否 %","上限要求","競合","RSS MiB"],fixed)
    return app_summary, quality, h1


def graph_tables(result):
    graph = result["sets"]["full","graph"]
    examples = []
    for d in select(result["pairs"],target="graph",size=16384,workers=7,control="ss-auto"):
        current = one(graph,**comparable(d,"ss-auto"))
        reference = one(graph,**dict(comparable(d,"seq"),workers=1))
        staged = one(graph,**dict(comparable(d,"staged"),workers=1))
        direct = one(graph,**comparable(d,"direct"))
        examples.append([condition(d).replace(" · N=16,384",""),number(reference["wall_ms"]),
                         number(staged["wall_ms"]),number(direct["wall_ms"]),
                         number(one(graph,**dict(comparable(d,"ss-auto"),workers=1))["wall_ms"]),
                         number(current["wall_ms"]), ratio(d), number(current["baseline_ratio"]),
                         number(current["mean_width"])])
    main = table(["条件","逐次 ms","段階別逐次 ms","直接 7 人 ms","SS 1 人 ms","SS 7 人 ms",
                  "SS 1 人 ÷ 7 人","逐次 ÷ SS 7 人","平均段階幅"],examples)
    details = []
    for method in ("seq","staged","direct","mutex","ss-auto","ss-cell","ss-identity","tl2","norec"):
        instances=select(graph,method=method)
        counts=Counter()
        for d in instances:
            counts.update(decode(d["reasons"]))
        details.append([method, sum(counts.values()), counts["ok"], counts["retry_limit"], counts["timeout"]])
    return main, table(["方式","予定","完了","試行上限","時間切れ"],details)


def external_table(result, copies):
    external = result["sets"]["full","external"]
    memory = result["sets"]["memory","external"]
    key = "wall_ms" if copies == 1 else "trajectories_s"
    entries = select(result["pairs"],stage="full",target="external",copies=copies)
    rows = []
    for d in entries:
        if d["control"] not in ("kasim","mod"):
            continue
        method = d["control"]
        args = [comparable(d,m) for m in ("ss-auto",method)]
        current, base = [one(external,**spec) for spec in args]
        def observation(spec):
            observed = one(memory,**spec)
            lo, hi = observed["observed_processes_min"], observed["observed_processes_max"]
            return [number(observed["group_rss_mib"]), str(lo) if lo==hi else f"{lo}〜{hi}"]
        rows.append([name(d["case"],d["size"],d["shape"]),method,number(current[key]),number(base[key]),
                     ratio(d,key),number(current["changes"]),number(base["changes"]),
                     *observation(args[0]), *observation(args[1])])
    unit = "ms" if copies == 1 else "軌道/秒"
    return table(["条件","外部","SS "+unit,"外部 "+unit,"外部時間 ÷ SS 時間" if copies==1 else "SS 処理率 ÷ 外部処理率",
                  "SS 変更数","外部変更数","SS 群 MiB","SS 観測数","外部群 MiB","外部観測数"],rows)


def bundle_links(prefix):
    links = []
    for stage, target, title in [
        ("full","remesh","上流 remesh"),("full","honeycomb","H1・H2"),("full","graph","G2"),
        ("full","external","G3 性能"), ("memory","external","群メモリ"),
        ("batch","graph","候補数の選定"), ("diagnostic","honeycomb","遅延 H1"),("diagnostic","graph","遅延 G2"),
        ("issue41","line","追加 #41 固定結合"),("flow","full","追加 動的ポリマー")]:
        path = f"../results/applications/{prefix}-{stage}/{target}/"
        exports = [("report.html","図表"),("summary.csv","集計"),("samples.csv","全点")]
        if stage=="full" and target=="honeycomb":
            exports.append(("quality.csv","品質"))
        links.append(f"<div><b>{title}</b><br>"+"".join(f'<a href="{path}{f}">{label}</a>' for f,label in exports)+"</div>")
    path = f"../results/applications/{prefix}-summary/"
    dist = "../results/applications/g3-20261226/graph/"
    links.append(f'<div><b>分布と判定</b><br><a href="{dist}report.html">判定</a><a href="{dist}summary.csv">集計</a><a href="{path}cdf.csv">累積分布</a><a href="{path}waiting.csv">待ち時間</a></div>')
    links.append(f'<div><b>照合と比較</b><br><a href="{path}runs.csv">全実行 ID</a><a href="{path}comparisons.csv">対照比・資源差</a></div>')
    links.append(f'<div><b>単一軌道と処理率</b><br><a href="{path}widths.csv">段階幅の試算</a><a href="{path}throughput.csv">独立軌道の処理率</a></div>')
    links.append(f'<div><b>元記録・監査資料</b><br><a href="../results/applications/{prefix}-evidence.tar.xz">一括保存用 tar.xz</a><a href="{path}SHA256SUMS">SHA-256 一覧</a></div>')
    return "".join(links)


def issue41(result):
    path = f'../results/applications/{result["prefix"]}-issue41/line/'
    # Reproduce issue #41 from the pinned 210-row source, not rounded values from the post.
    def m5(size,mode,workers):
        rows = select(result["original"],sites=str(size),mode=mode,threads=str(workers))
        require(len(rows)==5, "missing M5 sample")
        return median(int(d["total_ns"]) for d in rows)/1e6
    rows = []
    for n in (65_536,1_000_000):
        baseline = m5(n,"serial",1)
        for workers in (2,4,16):
            trial = m5(n,"distributed",workers)
            rows.append(["M5 Pro · 元の 32 bit",f"{n:,}",workers,f"{baseline:.2f}",
                         f"{trial:.2f}",f"{baseline/trial:.3f}","—","—","—"])
        for version, label in (("original32","元の 32 bit"),("current32","現行 32 bit"),
                               ("current64","現行 64 bit")):
            batch = select(result["line"],version=version,sites=n)
            base = one(batch,mode="serial")
            for p in (2,4,7):
                r = one(batch, mode="distributed",threads=p)
                rows.append(["HX90 · "+label, f"{n:,}", p, f'{base["total_ns"]/1e6:.2f}',
                             f'{r["total_ns"]/1e6:.2f}',f'{r["total_issue_ratio"]:.3f}',
                             f'{base["wall_ns"]/1e6:.2f}', f'{r["wall_ns"]/1e6:.2f}',
                             f'{r["wall_issue_ratio"]:.3f}'])
    grid = table(["実機と版幅","使用セル数","並列数","逐次 ms","分散 ms","逐次比","逐次全体 ms",
                  "分散全体 ms","全体の逐次比"], rows)
    old = select(result["line"],version="original32",sites=1_000_000)
    serial = one(old,mode="serial")
    parallel = one(old,mode="distributed",threads=7)
    central = one(old,mode="aligned",threads=7)
    ordered = one(old,mode="global",threads=7)
    return f"""<p><a href="https://github.com/ytakano/effect_stm/issues/41">Issue #41 の本文</a>にある
4.52 倍は M5 Pro・16 スレッドで全域をランダムに更新したときの反応速度比。この実行では同じ結合の入力順を保証していない。
診断版の 13.00 倍は区間をまたぐ反応を外した条件である。今回の比較には、境界の反応を残し、要求ごとの戻り値も逐次版と照合したデータを使った。</p>
<p><a href="https://github.com/ytakano/effect_stm/issues/41#issuecomment-8033173302">Issue #41 の最後の追試</a>は
100 万セル・16 ワーカーで 11.97 倍を報告している。元の実装を今回の HX90 でも動かすと、同じ区間で
<b>{serial["total_ns"]/1e6:.2f} → {parallel["total_ns"]/1e6:.2f} ms（7 ワーカーで {parallel["total_issue_ratio"]:.2f} 倍）</b>、
入力作成と全照合も含めて {parallel["wall_issue_ratio"]:.2f} 倍だった。
4 ワーカーに揃えると元の計時区間で M5 Pro が {m5(1_000_000,"serial",1)/m5(1_000_000,"distributed",4):.2f} 倍、
HX90 が {one(old,mode="distributed",threads=4)["total_issue_ratio"]:.2f} 倍。両機で固定結合の処理は速くなった。</p>
<div class="cards"><article><span class="tag">#41　固定された隣接対</span><h3>400 万件をまとめて分担できる</h3>
<p>直線上の A–B と B–C は、B の左右の別々のビットを操作する。A–B の要求順と B–C の要求順をそれぞれ守り、境界での同時更新を STM で保護すれば、各応答も順番どおりに再現できる。各要求は確率 ¾ で結合、¼ で切断。</p></article>
<article><span class="tag">G2　親子が変わる分岐</span><h3>別の結合が次の判断を変える</h3>
<p>A が根で A–B–C が鎖なら、先に B–C を外すと B が葉になり、次に A–B を外せる。順が逆なら最初の A–B は外せない。遊離ユニットを異なる親が取り合う場合も順序が効く。</p></article></div>
<p>HX90 の固定結合の 100 万セル・7 ワーカーでは、全域にアクセスし同じ結合の順番を待つ方式でも
{ordered["total_ns"]/1e6:.2f} ms（逐次比 {ordered["total_issue_ratio"]:.2f} 倍）だった。
担当範囲を固定し、同じ担当先で振り分けを 1 人から全員に移すと、分類が
{central["schedule_ns"]/1e6:.2f} → {parallel["schedule_ns"]/1e6:.2f} ms、分類と更新の合計が
{central["total_ns"]/1e6:.2f} → {parallel["total_ns"]/1e6:.2f} ms に短縮した。
競合回数の中央値は中央振り分けで {central["conflicts"]} 回、分散で {parallel["conflicts"]} 回。キャッシュ転送量は未測定。
現行 64 ビット版は逐次の時間も長いため、倍率だけで版幅を選べない。</p>
<details><summary>M5 Pro と HX90 の分散バッチを同じ区間で比べる</summary>
<p>この表に限り元の報告と同じく、5 シードの逐次時間の中央値 ÷ 分散時間の中央値。
最初の比較は振り分け、スレッド起動・終了、更新、結果記録まで。全体はプロセス起動・終了、要求の生成、ストア準備、照合と出力も含む。
使用範囲が 65,536 セルでも、ストアの初期化と事後照合は 100 万セル分を行う。
M5 Pro は Rust 1.100.1、HX90 は 1.99.1 で CPU を固定。16 セル単位の分担は 32 ビット版で 128 B、64 ビット版で 256 B。
HX90 のキャッシュラインは 64 B。2・4 ワーカーでは境界の整列の有無で担当が変わらない。</p>{grid}
<p>HX90 の {result["line_trials"]:,} 回は全要求の ID・応答・全セルを逐次モデルに照合し、M5 Pro の記録とも生成・切断数が一致した。
1 回 3 試行、同一入力の再投入は最大 1,024 回。G2 の本測定とは分けた。
<a href="https://github.com/ytakano/effect_stm/blob/d480dfbefe2ba1d81b0a138cb2fe7816f5c7c545/crates/effect-stm/examples/polymer_schedule.rs">元のコード</a>　
<a href="{path}checks/schedule.csv">元の 210 件</a>　<a href="{path}report.html">HX90 の全方式</a>　
<a href="../bench/applications/issue41/README.md">再現手順</a></p></details>"""


def mesh_section(result):
    app, quality, fixed = mesh_tables(result)
    pair = one(result["pairs"],case="remesh",control="upstream")
    mesh = result["sets"]["full","honeycomb"]
    big = select(mesh,case="h2",shape="jitter",size=512,workers=7)
    rows = [[d["method"], number(d["convert_in_ns"]/1e6,5), number(d["search_ns"]/1e6,5),
             number(d["update_ns"]/1e6,5), number(d["convert_out_ns"]/1e6,5), number(d["changes"]),
             number(d["min_angle"],4), number(d["p05"],4), number(d["wall_ms"],5)] for d in big]
    breakdown = table(["方式","入力変換 ms","候補探索 ms","更新 ms","出力変換 ms","反転数","最小角 °",
                       "角度 p05 °","全体 ms"],rows)
    q = result["quality"]
    fraction, p05, minimum = [median(d[k] for d in q["irregular"]) for k in ("fraction","p05","min_angle")]
    return f"""<h3>実アプリ　同一出力までの実時間は増えた</h3>
<p>上流付属の shape.vtk（境界 88 点）で分割・縮約・反転などを 2 周。1 コアで全 18 回の CMAP が同じ値になり、
別検査では頂点 316・辺 822・面 506 の全アンカーも一致した。上流 ÷ SS 自動は {ratio(pair)}。
SS 自動のピーク RSS の増分は {pair["rss_mib_delta"]:.2f} MiB。</p>{app}
<p>SS 自動は反転工程の前後に約 45 ms を使った。上流は CMap2 を直接操作する。追加の表現を作り、戻す時間が
この入力での反転そのものより長い。最小角はほぼ 0° で、最小角が 30° 未満の面は 201 枚。
この試験が示すのは元の出力の再現性で、細長い面が残る。</p>
<h3>合成格子　辺長の目標を満たした 12 条件</h3>
<p>辺長 ℓ に対して全辺の Σ max(0, |ℓ − 1| − 0.2) を初期値の 70% 以下にする。内点をずらした格子は
全 288 回が 1 走査で到達し、同じ入力・seed では最終状態のハッシュも一致した。
512²・7 ワーカーの内訳は次の通り。上流では CMap2 を組み立て、論理配置に戻す時間の寄与が大きい。
各列は個別の中央値で、全体には起動・品質計算・検査等も入る。</p>{breakdown}
<p class="note warn">規則格子の 288 回は初期達成。不規則な 128² 格子の 96 回はすべて 5 走査で未達。
後者の SS 自動・7 ワーカーでは終了時の超過量が初期の {fraction*100:.2f}%、角度の p05 が {p05:.2f}°、最小角が {minimum:.5f}°。
同じ seed の最終ハッシュが {min(q["variants"])}〜{max(q["variants"])} 種類に分かれた。いずれも到達時間の倍率から除外した。</p>
<details><summary>各格子の到達数・時間・最大 RSS　1 人と 7 人</summary>{quality}
<p>観測メモリは初期達成・未達も含む。<a href="../results/applications/{result["prefix"]}-full/honeycomb/report.html">各走査の品質と処理時間の曲線</a></p></details>
<h3>固定候補　成功した反転と上限を併記</h3>
<p>H1 は同じ候補列を全件処理する。内点変位 512²・一様・7 人の SS 自動は処理中に毎秒約 446 万回、
fast-stm は約 168 万回反転した。一方で全体時間の中央値はそれぞれ 877 ms と 810 ms で、SS 自動は
6 回のうち 4 回に試行上限があった。格納と初期化、操作中の処理率、未完了の要求を分けて読む必要がある。</p>
<details><summary>512² の 3 種類の候補列と 8 方式</summary>
<p>uniform は一様、hot は中央に 80% 集中、disjoint は近傍を共有しない候補列。
上限なしは 1 件も試行上限に達しなかった実行数。全要求が応答した H1 は上限到達時も時間と処理率を表示する。
fast-stm は再試行回数を制限しない。逐次・Mutex など STM 以外の競合欄は STM 試行を行わないため 0。</p>
{fixed}</details>"""


def graph_section(result):
    main, counts = graph_tables(result)
    a = select(result["sets"]["full","graph"],method="ss-auto")
    speedups = [d["speedup_ratio"] for d in a if d["speedup_pairs"]]
    raw = select(result["points"]["full","graph"], method="ss-auto")
    require(len(speedups)==144 and max(speedups)<1 and len(raw)==1152
            and all(d["conflicts"]==0 and d["status"]=="ok" for d in raw),
            "reconsider G2 conclusions")
    rows = []
    for case, shape, prob in (("social","star",0),("social","ring",0),("chain","one",0),("branch","many",0)):
        spec = dict(case=case, shape=shape, prob=prob, size=16384, workers=7, clock="continuous")
        d = one(a,**spec)
        pool = select(result["widths"],**spec)
        single, load, speed = [median(t[k] for t in pool) for k in
                               ("single_fraction","busiest_fraction","unit_speedup")]
        rows.append([condition(d).replace(" · N=16,384",""),number(d["requests"]),number(d["changes"]),
                     number(d["stages"]),number(d["mean_width"],4),f"{single*100:.3f}%",
                     f"{load*100:.2f}%",f"{speed:.5f}",number(d["speedup_ratio"],4)])
    widths = table(["連続時刻","候補数","変更数","段階数","平均幅","幅 1 の段階","最多担当の比率",
                    "均一費用の試算","実測 1 人 ÷ 7 人"],rows)
    return f"""<h3>一つのシミュレーションを分ける</h3>
<p><b>軌道</b>は初期状態から終了までの 1 回のシミュレーションを指す。たとえば、結合して木が伸びる、
葉以外を外そうとして変化しない、葉が外れて遊離する、という一連の経過である。ここでは抽選時刻、候補、無変更の理由まで順番に比較する。</p>
<ul><li><b>意見の模倣・張り替え</b>　意見 0 と 1 が半分ずつの環または星に葉間の辺を 1 本足したグラフ。
辺と向きを抽選し、異なる意見なら確率 1 − p で模倣し、確率 p で同意見の相手への張り替えを試みる。p は 0・½・1。</li>
<li><b>直鎖・分岐ポリマー</b>　半数を遊離させ、残りを 1 個または N/16 個の根から伸びる鎖に配置する。
直鎖は子 1 個、分岐は左右各 1 個。遊離ユニットを空いた位置に結合するか、葉を解離する。
結合・解離の定数はともに 1。適格な組ごとの結合率は 1/N、各葉の解離率は 1。</li></ul>
<p>本測定の SS 自動 {sum(d["ok"] for d in a):,} 回では競合がなく、同一入力の逐次版と候補記録・最終状態のハッシュが一致した。
48 入力 × 3 配置の 1 人比は {min(speedups):.3f}〜{max(speedups):.3f} 倍。3・5・7 人で短縮した条件はない。</p>
<h3>どこで時間を使ったか</h3>
<p>16,384 ユニット・根 1,024 個の分岐では、約 491 万件を約 17,677 組、37,028 段階に分けた。
段階分けのない逐次 Rust は 287.68 ms、段階別の直接更新 1 人は 398.83 ms。
STM を使わない同じ配布方式も 1 人 399.54 ms から 7 人 860.06 ms に伸びた。
SS 自動は 623.44 → 910.98 ms（0.685 倍）。試行の競合だけを減らしても、先頭ワーカーによる抽選、
依存判定、段階ごとの配布・回収、番号順の記録が残る。</p>{widths}
<p class="muted">N=16,384、7 人、各 6 回。均一費用の試算は各段階の候補数を w とした
Σw ÷ Σ⌈w/7⌉。全候補の更新を同じ費用とし、それ以外の作業をゼロと置いた参考値。
実測の上限を保証しない。星では幅がほぼ常に 1 だが、分岐では更新の分担が均等でも全体が遅くなった。</p>
<details><summary>N=16,384 の全 16 入力で逐次・直接更新・SS 自動を比較</summary>{main}</details>
<details><summary>全 8,640 件の方式別完了数</summary>{counts}
<p>上限に達した軌道はそこで中断し、部分的な処理を完了数に加えない。上限の内訳は NOrec 601 軌道、TL2 10 軌道。
同じ段階に投入済みの候補を回収したため、上限に達した要求は 611 軌道で計 782 件だった。</p></details>"""


def flow_section(result):
    entries = result["flow"]
    stages = select(entries,method="ss-auto",mode="pipe")
    require(len(stages)==12 and min(d["plain_ratio"] for d in stages)>1, "check role results")
    def table_row(d):
        return [d["method"], d["mode"], d["workers"], f'{d["wall_ms"]:.2f}', f'{d["cpu_ms"]:.2f}',
                f'{d["rss_mib"]:.2f}', f'{d["plain_ratio"]:.3f} [{d["plain_q1"]:.3f}, {d["plain_q3"]:.3f}]',
                f'{d["g2_seq_ratio"]:.3f}', number(d.get("components_ratio"),4)]
    spec = dict(case="branch",shape="many",size=16384)
    rows = []
    for method, mode, p in [
            ("seq","g2",1),("seq","plain",1),("seq","pipe",3),
            ("ss-auto","g2",1),("ss-auto","g2",7),("ss-auto","plain",1),
            ("ss-auto","draw",2),("ss-auto","trace",2),("ss-auto","pipe",3),
            ("ss-auto","components",1),("ss-auto","components",7),
            ("ss-auto","mixed",3),("ss-auto","mixed",5),("ss-auto","mixed",7),
            ("ss-cell","plain",1),("ss-cell","pipe",3),("ss-cell","mixed",7)]:
        rows.append(table_row(one(entries,**spec, method=method,mode=mode,workers=p)))
    detail = table(["更新","分担","合計 CPU","全工程 ms","CPU ms","RSS MiB","同方式 plain 比 [Q1, Q3]",
                    "元の逐次 Rust 比","成分分割 1 人比"],rows)
    inputs=[]
    for d in sorted(stages, key=lambda r:(r["size"],r["case"],r["shape"])):
        spec = {k:d[k] for k in ("case","shape","size","method")}
        plain, comp, mix = [one(entries,**spec,mode=mode,workers=n)
                            for mode,n in (("plain",1),("components",7),("mixed",7))]
        inputs.append([name(d["case"],d["size"],d["shape"]), f'{plain["wall_ms"]:.2f}',
                       f'{d["plain_ratio"]:.3f}', f'{d["plain_seq_ratio"]:.3f}', f'{d["g2_seq_ratio"]:.3f}',
                       f'{comp["plain_ratio"]:.3f}', f'{mix["plain_ratio"]:.3f}',
                       f'{mix["busiest"]*100:.2f}%',number(mix["max_component"],4)])
    all_rows = table(["SS 自動","plain ms","3 人の役割分担","3 人の逐次 Rust 比（同じバッファ）",
                      "3 人の逐次 Rust 比（元の G2）","7 人の成分分割","7 人で両方",
                      "両方での最多担当率","最大成分内の件数"],inputs)
    return f"""<p><b>同じ軌道でも、抽選・更新・記録を重ねると時間を短縮できた。</b>
#41 の追試後に追加した {result["flow_trials"]:,} 回を本測定と分け、同じ 6 シードで対照も測り直した。
直鎖と分岐の全 12 入力で、SS 自動の 1 人版に対して 3 人の役割分担が
{min(d["plain_ratio"] for d in stages):.2f}〜{max(d["plain_ratio"] for d in stages):.2f} 倍になった。</p>
<div class="cards"><article><span class="tag">A　/　役割で分ける</span>
<h3>3 人で違う部分を同時に進める</h3>
<p>1 人目は次の組の乱数を作る。2 人目は今の組を順番に更新する。3 人目は前の組を候補番号順にハッシュ化する。
4 個のバッファを使い回す。1 軌道のグラフを更新するのは 1 人だけ。</p></article>
<article><span class="tag">B　/　更新を分ける</span>
<h3>同じユニットに触れる操作を集める</h3>
<p>1,024 件ごとに結合候補の親と子、解離候補と組の開始時の親を結ぶ。組の途中で新しい親ができる場合も、
先行する結合候補が両者を結んでいる。この連結成分ごとに 1 人が元の順で処理する。組内の待ち合わせを省ける。</p></article></div>
<p>分岐 16,384・根 1,024 個で、SS 自動の 1 人版（plain）は 500.45 ms。B だけの 7 人は 470.92 ms、
A だけの 3 人は 321.39 ms、A と B を組み合わせた 7 人は 309.28 ms だった。
B の分割費を含む 1 人版との比は 2.02 倍、分割費を省いた plain との比は 1.62 倍。
3 人から 7 人への短縮は約 12 ms で、合計 CPU 時間は増えた。</p>
<p class="note">同じ追試の STM なしの逐次 Rust は、元の G2 が 287.00 ms、同じバッファ処理を使う plain が 262.00 ms。
抽選と記録を別コアに置くと 110.86 ms（plain 比 2.36 倍）だった。
SS 自動の 3 人が元の逐次 Rust を上回ったのは 12 入力中 {sum(d["g2_seq_ratio"]>1 for d in stages)} 入力。
同じバッファを使う逐次 Rust を上回ったのは {sum(d["plain_seq_ratio"]>1 for d in stages)} 入力だった。
いずれも 6 対の倍率の中央値が 1 を超えた数で、統計的な有意差を示す件数ではない。
全候補の順序ハッシュを作るのは今回の計測条件で、この処理を必要としない用途への一般化はできない。</p>
<details><summary>分岐 16,384・根 1,024 個の方式別時間とメモリ</summary>
<p>g2 は最初のプログラム。plain は 1 人、draw は抽選専任、trace は記録専任、pipe は両方に専任を置く。
components は B、mixed は A と B。CPU 数は専任を含み、CPU 時間は全スレッドの合計。初期化と処理の境界が異なるため全工程で比較した。</p>
{detail}</details>
<details><summary>全 12 入力の倍率と、最多担当のワーカーが処理した割合</summary>
<p>逐次 Rust 比の 2 列はそれぞれ指定の逐次 Rust、他の倍率は同じ入力の SS 自動の plain が基準。64 ユニットではほとんどの候補がつながり、1 人に集中した。
16,384 では成分が小さく、分岐で約 4,800 組まで待ち合わせを減らせた。最大成分内の件数も 6 回の中央値。</p>{all_rows}</details>
<p>全件で最終状態、各応答の個数、順序ハッシュが逐次版と一致した。別の 372 件で逐次モデルと各候補を直接照合した。
追加費用は 1 組 B 件、接触頂点 U、成分 C、更新者 P 人で償却 O(B α(U) + CP + P)、保持領域は全 N 頂点に対し O(N + PB) と取引ログ。
<a href="../bench/applications/flow/README.md">割当の根拠・実装・検査</a>　
<a href="../results/applications/{result["prefix"]}-flow/full/report.html">全 372 条件の詳細</a></p>"""


def external_section(result):
    rows = []
    for tool in ("kasim","mod"):
        params = dict(target="external",stage="full",control=tool)
        for copies in (1,3,5,7):
            entries = select(result["pairs"],**params,copies=copies)
            field="wall_ms" if copies==1 else "trajectories_s"
            ratios = [d[field+"_ratio"] for d in entries]
            rows.append(["KaSim" if tool=="kasim" else "MØD", copies,
                         "実時間" if copies==1 else "完了軌道 / 秒",len(entries),
                         sum(d["pairs"] for d in entries),f"{min(ratios):.3f}",f"{max(ratios):.3f}"])
    grid = table(["外部方式","軌道数","指標","条件数","完了対","最小倍率","最大倍率"],rows)
    rates = select(result["throughput"],method="ss-auto",copies=7)
    sample = one(rates,case="branch",size=1024,shape="one")
    obs = result["points"]["memory","external"]
    partial = sum(d["group_rss_mib"] is not None and d["observed_processes"]<d["copies"] for d in obs)
    missing = sum(d["group_rss_mib"] is None for d in obs)
    return f"""<p>1 軌道の倍率は外部時間 ÷ SS 自動時間、複数軌道では SS 自動処理率 ÷ 外部処理率。
表は各条件の対ごとの比の中央値が取る範囲。全 840 起動組が終了した。
モデル生成や初期化の費用が大きい小規模入力もあり、個々の反応の速さをこの倍率から推定することはできない。</p>{grid}
<h3>独立な試行を同時に流す場合</h3>
<p>1 コアで完結する 7 本を別々の乱数で並行実行した。1 本ずつ実行したときと比べ、SS 自動は
{len(rates)} 入力で毎秒の完了数が {min(d["ratio"] for d in rates):.2f}〜{max(d["ratio"] for d in rates):.2f} 倍となった。
分岐 1,024・根 1 個では 27.31 → 160.41 軌道/秒（{sample["ratio"]:.3f} 倍
[{sample["q1"]:.3f}, {sample["q3"]:.3f}]）。1 本の完了を早めたい場合は前節の比較が対応する。</p>
<p class="muted">群 MiB は別試験で各実行中に観測した RSS 合計の最大値の中央値。
観測数は 2 回の各回で同時に観測できた最大プロセス数の範囲で、KaSim では起動用プロセスも含む。
{len(obs)} 回のうち {missing} 回はメモリが欠測、別の {partial} 回で最大観測数が軌道数を下回った。
特に SS 自動の 64 頂点・7 軌道では 12 回すべてで 5〜6 プロセスしか同時に観測できず、7 本分のピークは判断できない。</p>
<details><summary>1 軌道ずつ　15 組の所要時間・実際の変更数・メモリ</summary>{external_table(result,1)}</details>
<details><summary>7 軌道ずつ　15 組の処理率・合計変更数・メモリ</summary>{external_table(result,7)}</details>"""


def versions_section(result):
    rows=[]
    for title, key in (("H1","h1"), ("H2","h2"), ("remesh","remesh"), ("G2","graph")):
        for control in ("ss-cell","ss-identity"):
            selection = {"target":"graph"} if key=="graph" else {"case":key}
            items = select(result["pairs"],stage="full",control=control,**selection)
            timing = [d["wall_ms_ratio"] for d in items if d["wall_ms_pairs"]]
            processing = [d["process_ms_ratio"] for d in items if d["process_ms_pairs"]]
            if not timing:
                continue
            rows.append([title,control,f'{len(timing)} / {len(items)}',sum(d["wall_ms_pairs"] for d in items),
                         sum(x>1 for x in timing),f"{min(timing):.3f}〜{max(timing):.3f}",
                         f'{sum(x>1 for x in processing)} / {len(processing)}' if processing else "—"])
    grid = table(["対象","対照","比較可能 / 全条件","完了対","自動が短い条件","対照 ÷ 自動",
                  "処理だけで自動が短い条件"],rows)
    return f"""<p>自動推論の指定がセル別に戻った実行はなかった。H1 では 432 回中、試行上限を含んだのが自動 71 回、
セル別 88 回、恒等表 111 回。1 回でも両側がそろった条件で対ごとの倍率を求めた。わずかな差を有意差とは扱わない。</p>{grid}
<p>H1・H2 は dart スロットの前後 2 語を共有する。内点変位 512² の 1,572,865 群・3,145,730 語で、
静的なストアは自動とセル別ともに 150,995,048 バイト。H2 の 7 ワーカーで最大 RSS は 701.08 と 593.14 MiB、
更新区間は 12.92 と 14.34 ms、入力変換は 356.55 と 273.48 ms。操作の短縮が全工程の短縮にはつながらなかった。</p>
<p>意見モデルは端点対と隣接対を 3N 群・6N 語に、ポリマーは親と位置を N 群・2N 語にまとめた。
分岐 16,384・根 1,024 個ではストアが両方式 1,048,592 バイト、作業領域は各 288 バイト。
G2 の SS 自動とセル別の時間比は 1 付近に分布した。適用した群、戻り理由、型サイズは実行ごとの CSV に記録した。</p>"""


def timing_section(result):
    t = result["temperatures"]
    ms = result["overhead"]["rows"]
    tsc = median(d["tsc"]["p50_ns"] for d in ms)
    instant = [d["instant"]["p50_ns"] for d in ms]
    samples = result["samples"]
    checks = []
    for run in result["cppc"]["loads"]:
        row = [run["spec"]["workers"]]
        for period in (run["rows"][:10],run["rows"][-10:]):
            row += [f'{median(t["process_ns"] for t in period)/1e6:.2f}',
                    f'{median(r["nominal_equivalent_mhz"] for t in period for r in t["estimate"]):.0f}',
                    f'{max(t["tctl_millidegrees_c"] for t in period)/1000:.1f}']
        checks.append(row)
    grid = table(["人","初期 ms","初期換算 MHz","初期最高 °C","終盤 ms","終盤換算 MHz","終盤最高 °C"],checks)
    return f"""<p>Ryzen 9 5900HX、Ubuntu 24.04、SMT 無効、Rust 1.99.1 release。CPU 0 は制御専用、
2・4・6・8・10・12・14 を順に使った。本測定 {len(t)//2} 区間の前後の Tctl は {min(t):.3f}〜{max(t):.3f}°C。
各区間でスワップのページカウンタに変化はなかった。区間途中の温度ピークは測っていない。</p>
<p>H1 の診断 60 回で {samples["honeycomb"]:,} 要求、G2 の 192 回で {samples["graph"]:,} 要求を記録。
棄却された時計は 0 件。RDTSCP の校正は {min(result["ticks"])/1e9:.6f}〜{max(result["ticks"])/1e9:.6f} GHz。
100 ms を目安に基準と照合し、CPU 移動、逆行、読取り幅、コア間のずれを再検査した。
TSC の刻みはコアの実効動作周波数を示さない。</p>
<p>128²・内点変位・一様・7 人の H1 では全要求 p50 / p99 が SS 自動 120 / 1,448 ns、
fast-stm 416 / 1,523 ns。反転成功だけの p99 は 1,633 / 1,833 ns。
G2 の分岐 1,024・根 64 個・7 人の SS 自動は 120 / 311 ns。G2 の成功にはコミットした無変更も入る。
各値は各実行の分位点の中央値。</p>
<p class="note">空区間を各 CPU で 65,536 回ずつ計時した。TSC の p50 のコア間中央値は {tsc} ns、
Instant の各 p50 は {min(instant):,}〜{max(instant):,} ns。G2 の診断では抽選と依存判定の区切りごとに
Instant を読むため、細かな工程の合計には計時の負荷も含まれる。主測定の時間の内訳には使わず、
空区間の値も差し引かない。</p>
<details><summary>設定周波数と負荷時の確認</summary>
<p>CPUFreq は全コア performance、上下限 3.2 GHz。負荷中の scaling_cur_freq は 400 MHz の表示が続いた。
別試験で同じ分岐入力を 45 回ずつ実行し、最初と最後の 10 回について処理時間と
<a href="https://docs.kernel.org/admin-guide/acpi/cppc_sysfs.html">Linux の CPPC カウンタ</a>を照合した。</p>{grid}
<p>換算値は reference_perf × Δdelivered / Δreference を nominal_perf で割り nominal_freq を掛けた参考値。
各コア・実行の中央値で、周波数を直接測った値ではない。実効クロックが 3.2 GHz に固定されたとは主張しない。</p></details>"""


def replay_section(result):
    statuses = Counter()
    rows = []
    for stage in ("smoke","batch","verify","memory","pilot","full","diagnostic"):
        for (s,target), trial in result["stats"].items():
            if s!=stage:
                continue
            rows.append([s,target,result["plans"][s,target]["count"],trial.total(),
                         trial["ok"],trial["initial"],trial["unreached"],trial["retry_limit"],trial["timeout"]])
            if stage=="full":
                statuses.update(trial)
    require(statuses == Counter(ok=11526,initial=288,unreached=96,retry_limit=1392),
            "reconsider cutoffs")
    grid = table(["段階","対象","予定","実績","正常","初期達成","未達","試行上限","時間切れ"],rows)
    meta = result["plans"]["full","graph"]["metadata"]
    return f"""<p>本測定は 2026 年 12 月 26 日 22 時 42 分〜23 時 33 分（日本時間）。測定本体は <code>{escape(meta["binding"]["revision"][:12])}</code>、
実行 ID は <code>{escape(result["prefix"])}</code>。本測定の全 {statuses.total():,} 件について、
予定と実績の ID、入力、順序、方式、バイナリの記録、実行環境を照合した。
正常 {statuses["ok"]:,} 件、規則格子の初期達成 288 件、不規則格子の未達 96 件、
試行上限あり 1,392 件。時間切れ、容量超過、不変条件違反はなかった。</p>
<p>試行上限のうち 781 件は H1 の一部要求、611 件は G2 の途中終了。外部比較の群 RSS の標本は 280 回中 2 回で
観測前に終了したため欠測。#41 と役割分担は追加実験で、上の件数に含めない。</p>
<details><summary>全段階の予定と実績</summary>{grid}
<p>各行は起動組数。外部比較の複数軌道は同時に起動する本数をまとめて 1 組と数える。
G3 の統計判定用標本と外部比較の性能測定は別系列。条件数と標本数を混同しない。</p></details>
<p>ワークスペース、個別機能、2 ターゲット、上流出力と外部モデル、依存・リンク、反例と再集計を検査した。
独立レビューで判定資料と実行物の取り違え、上限のある測定の集計漏れ、環境記録の欠落などを修正した。
長時間の網羅探索は行っていない。<a href="../bench/applications/verification.md">指摘・修正・検査範囲</a></p>
<p class="muted">以下の CSV・詳細図・元記録はローカルの results/applications/ に置いた。
この文書の表と対話図は単一の HTML で閲覧できる。</p>"""


def sections(result):
    intro = """<div class="cards"><article><span class="tag">01　/　実アプリ・1 コア</span>
<h3>同一のメッシュを出力</h3><div class="stat">104 → 144<span>ms</span></div>
<p>上流 remesh の辺反転を SS 自動に置換した。前後のデータ変換に約 45 ms かかり、最大 RSS も 8.38 から 25.52 MiB に増えた。</p>
<p>合成の内点変位格子では、同じ辺長目標まで上流 ÷ SS 自動が 6.07〜14.14 倍。不規則格子では全方式が未達。</p></article>
<article><span class="tag">02　/　1 回のシミュレーション</span><h3>分担の仕方で変わる</h3>
<div class="stat">0.685<span>倍　段階別に 7 人</span></div>
<p>分岐 16,384・根 1,024 個では、SS 自動の段階別並列版が 1 人より遅かった。
追試では分割を省いた 1 人版に対して、抽選・更新・記録を分けた 3 人で 1.56 倍、更新も分けた計 7 人で 1.62 倍になった。</p>
<a href="#flow">同じ候補列での追試</a></article>
<article><span class="tag">G3　/　独立した試行</span><h3>複数の試行は同時に進む</h3>
<div class="stat">5.87<span>倍　7 軌道の処理率</span></div>
<p>分岐 1,024・根 1 個で、毎秒 27.31 から 160.41 軌道に向上。1 コアでの同一モデル時刻までの時間は、比較できた 15 組で SS 自動が MØD・KaSim より短かった。</p></article></div>"""
    return dict(HEADLINE='<span>本測定の予定と実績</span><strong>13,302 / 13,302</strong>6 反復　·　最大 7 コア<br>追加実験は別集計',
                ANSWERS=intro, MESH=mesh_section(result), GRAPHS=graph_section(result),
                ISSUE=issue41(result), FLOW=flow_section(result), EXTERNAL=external_section(result),
                DISTRIBUTION=distribution(result), VERSIONS=versions_section(result),
                TIMING=timing_section(result), REPLAY=replay_section(result), LINKS=bundle_links(result["prefix"]))
