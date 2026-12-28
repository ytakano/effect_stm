"""Produce a self-contained Japanese summary of matched SS-STM comparisons."""
import argparse
from html import escape
import math
from pathlib import Path

from ..optimization.document import one, trial
from ..optimization.figures import OUTCOME, ci, fmt
from ..optimization.stats import metrics
from . import build
from .tables import CANDIDATES, DATA, completed, development, primary, read

HERE = Path(__file__).parent
BASE = "../bench/applications/reread"
NAMES = dict(aa="A/A", selective="1　選択的な再読", position="2　位置の照合",
             prefetch="3　ループ先読み", reread="参考　全再読",
             compact="2a　重複で位置を補正", ordered="2b　書込探索を短縮",
             deferred="3a　2反復目から先読み")
NAMES["deferred-aa"] = "3a の既定版同士"
TRIALS = ("compact", "ordered", "deferred")
APPS = dict(vacation="Vacation", intruder="Intruder", labyrinth="Labyrinth", kmeans="K-means",
            read8="read8", **{"private-inc": "private-inc", "hot-inc": "hot-inc"})
ENGINES = {"ss": "セル別", "ss-grouped": "版共有"}
LABELS = dict(speed="処理率", p99="p99", success="成功割合", limit="上限到達率")
PATTERNS = dict(single="1周", twice="同順2周", gather="間接2周", duplicate="重複あり", early="初回で終了")
FILES = dict(artifacts="識別情報", code="コード寸法", decisions="条件別判定", environment="環境",
             footprint="SPI の資源", generated="生成 DSL の資源", loops="合成負荷", reserve="予約診断",
             short="短い取引", stages="採取件数", stamp="STAMP", verdict="全体判定")
FILES["precision-12"] = "初回 A/A"


def badge(outcome):
    return f'<span class="badge {outcome}">{OUTCOME[outcome]}</span>'


def interval(row, field):
    factor = 100 if field in ("success", "limit") else 1
    center, tail = ci(row, field, factor).split(" ", 1)
    return f'<span class="interval">{center} <small>{tail}</small></span>'


def table(caption, labels, rows, *, sticky=True):
    head = "".join(f'<th scope="col">{label}</th>' for label in labels)
    body = []
    for row in rows:
        assert len(row) == len(labels)
        first, *rest = row
        cells = "".join(f"<td>{v}</td>" for v in rest)
        body.append(f'<tr><th scope="row">{first}</th>{cells}</tr>')
    cls = "scroll sticky" if sticky else "scroll"
    return (f'<div class="{cls}" tabindex="0" role="region" aria-label="{escape(caption)}">'
            f'<table><caption>{escape(caption)}</caption><thead><tr>{head}</tr></thead>'
            f'<tbody>{"".join(body)}</tbody></table></div>')


def heading(index, label):
    return f'<h2><span class="num">{index:02d}</span>{label}</h2>'


def plot(rows, field, label):
    points = [row[field+"_"+k] for _, row in rows for k in ("low", "median", "high")]
    values = [v for v in points if v is not None] + [1, 1.05]
    low, high = math.floor(10*min(values)-.2)/10, math.ceil(10*max(values)+.2)/10

    def x(value):
        return (value-low)/(high-low)*100

    def line(name, row):
        a, b, m = (row[field+"_"+k] for k in ("low", "high", "median"))
        band = ""
        if None not in (a, b, m):
            band = (f'<i style="left:{x(a):.4f}%;width:{x(b)-x(a):.4f}%"></i>'
                    f'<b style="left:{x(m):.4f}%"></b>')
        return (f'<div class="plot"><div class="flexline">{name}{interval(row, field)}</div>'
                f'<div class="bar" aria-hidden="true"><span class="parity" style="left:{x(1):.4f}%"></span>'
                f'<span class="threshold" style="left:{x(1.05):.4f}%"></span>{band}</div></div>')

    ticks = "".join(f'<span style="left:{i*25}%">{low+(high-low)*i/4:.2f}</span>' for i in range(5))
    guide = "選別の目安は1.05以上" if field == "speed" else "選別の目安は1.05以下"
    return (f'<figure class="box"><h3>{label}</h3><p class="muted">{guide}</p>'
            + "".join(line(name, row) for name, row in rows)
            + f'<div class="axis" aria-hidden="true">{ticks}</div></figure>')


def overview(data):
    rows = []
    for case in completed(data):
        main = primary(data, case)
        verdict = one(data["verdict"], comparison=case)
        rejected = verdict["rejected"]
        target = "reject" if rejected else "hold" if verdict["held"] else "pass"
        button = (f'<button type="button" class="interactive" hidden data-show="{case}" '
                  f'data-state="{target}">{OUTCOME[target]}の条件</button>')
        rows.append((NAMES[case], badge(main["decision"]), verdict["passed"], verdict["held"], rejected,
                     "範囲内" if verdict["within_resource_target"] else "超過", badge(verdict["decision"]), button))
    return (table("全条件を完了した候補の判定", ["候補", "主比較", "合格", "保留", "見送り", "資源", "全体", "条件表へ"], rows)
            + '<p class="note">主比較も残る59条件も判定に含む。1件でも見送りがあれば全体を見送り、'
              'それ以外で条件の保留または資源の超過があれば全体を保留する。</p>')


def screening(data, dev):
    rows = []
    for case in ("aa", "selective", "position", "prefetch"):
        value = one(dev["medians"], candidate=case, stage="main", stamp_ms=150)
        chart = {field+"_"+k: value[field+suffix] for field in ("speed", "p99")
                 for k, suffix in (("low", "_min"), ("median", ""), ("high", "_max"))}
        rows.append((NAMES[case], chart))
    archived = [(NAMES[c], primary(data, c)) for c in ("aa", "selective")]
    archived.append((NAMES["position"], one(dev["position"], app="labyrinth", input=1, method="ss", workers=7)))
    slower = [(name, f'{r["pairs"]} 対', interval(r, "speed"), interval(r, "p99"),
               "開発用の途中集計" if r["comparison"] == "position" else "全条件完了") for name, r in archived]
    main = one(dev["runs"], candidate="prefetch", stage="main", stamp_ms=150)
    guard = one(dev["runs"], candidate="prefetch", stage="guard", stamp_ms=150)
    labels = ["構成", "対数", "処理率比", "p99 比", "用途"]
    return (heading(1, "Labyrinth の主条件")
            + f'<p>入力1、セル別、7ワーカー。経路予約を含む全工程を既定版と各候補で150 msずつ実行し、'
              '処理率と全取引 p99 を別々に6対測った。'
              f'案3の主条件は約{main["seconds"]:.0f}秒、過去の回帰を調べる11条件を合わせて約'
              f'{(main["seconds"]+guard["seconds"])/60:.1f}分だった。ビルドと合成負荷の時間は別。</p><div class="grid">'
            + plot(rows, "speed", "処理率比　大きいほど高速")
            + plot(rows, "p99", "p99 比　小さいほど短い")
            + '</div><p class="note">点は対内比の中央値、帯と括弧内は6対の最小〜最大。細い実線は既定版と同じ1.00、'
              '破線は選別の目安の1.05。処理率は入力の復元や同期を含む。p99 は復元を除く。'
              '各候補に対して既定版を測り直している。短時間の結果で採否は決めない。</p>'
            + table("1実行2秒で測った同じ主条件　中央値と順位区間", labels, slower)
            + '<p class="note">案1の後、案2の測定中に開発用の選別へ移った。案2は確定した先頭12対を再生し、'
              '未完了の区間は含めなかった。案3は短時間測定を使った。測定時間の異なる標本は混ぜていない。</p>')


def selection(data, dev):
    def sample(case, stage, app, n):
        return one(dev["medians"], candidate=case, stage=stage, app=app, workers=n)

    position = one(dev["position"], app="labyrinth", method="ss", input=0, workers=3)
    prefetch = sample("prefetch", "short", "hot-inc", 1)
    duplicate = one(dev["medians"], candidate="compact", stage="guard", app="labyrinth", method="ss")
    read8 = sample("ordered", "short", "read8", 1)
    km = sample("deferred", "confirm", "kmeans", 3)
    rejects = one(data["verdict"], comparison="selective")["rejected"]
    reasons = {
        "selective": f'全60条件で{rejects}件見送り。版共有の Labyrinth と read8',
        "position": f'Labyrinth 入力0・セル別・3人で成功割合 {100*position["success_median"]:+.2f} pt（途中12対）',
        "prefetch": f'版共有 hot-inc・1人で処理率比 {fmt(prefetch["speed"])}（再確認12対）',
        "compact": f'Labyrinth 入力0・セル別・3人で成功割合 {100*duplicate["success"]:+.2f} pt（6対）',
        "ordered": f'版共有 read8・1人で処理率比 {fmt(read8["speed"])}（再確認12対）',
        "deferred": f'K-means 入力0・セル別・3人で p99 比 {fmt(km["p99"])}（2秒で再確認12対）',
    }
    rows = []
    for case, reason in reasons.items():
        r = one(dev["medians"], candidate=case, stage="main", stamp_ms=150)
        rows.append((NAMES[case], fmt(r["speed"]), fmt(r["p99"]), reason))
    return ('<h3>どの条件で次の評価を見送ったか</h3>'
            + table("主条件の短時間測定と、各案で問題になった条件の例",
                    ["構成", "主条件の処理率比", "主条件の p99 比", "主条件以外の観測"], rows)
            + '<p class="note">主条件は各案とも150 ms・6対。2a と 2b は案2、3a は案3を各々別のソースで改良した。'
              '処理率比と p99 比は各ソースの既定版に対する値。案2以降は開発用の比較で、正式な判定は行っていない。</p>'
              '<p>開発中は、合成負荷、主条件、過去に回帰した11条件の順に確認した。処理率比は主条件で1.05以上、'
              '他で0.97以上、p99 比は1.05以下を目安とした。STAMP では成功割合の低下と試行上限到達率の増加を'
              'それぞれ1ポイント以内とした。案1と案2では既に採取した長い測定も使った。</p>')


def watched(dev):
    items = []
    for run in dev["runs"]:
        stage = run["stage"]
        if stage == "main":
            continue
        title = {"guard": "回帰チェック", "short": "短い取引の再確認", "confirm": "境界3条件の再確認"}[stage]
        rows = []
        for row in dev["medians"]:
            if row["id"] != run["id"]:
                continue
            title_cell = APPS[row["app"]] + ("" if row["input"] is None else f' {row["input"]}')
            rows.append((title_cell, ENGINES[row["method"]], row["workers"], fmt(row["speed"], 4), fmt(row["p99"], 4),
                         *(fmt(100*row[k], 3) for k in ("success", "limit"))))
        timing = f'　{run["stamp_ms"]} ms' if run["stamp_ms"] else ""
        items.append(f'<details><summary>{NAMES[run["candidate"]]}　{title}{timing}　{run["pairs"]}対</summary>'
                     + table("各対の比と差の中央値", ["負荷・入力", "方式", "人数", "処理率比", "p99 比",
                               "成功差 pt", "上限差 pt"], rows) + '</details>')
    return ('<h3>開発中に先に確認した条件</h3>'
            + '<p>各構成の既定版と比較した。成功差と上限差はパーセントポイント（pt）。'
              '短い取引の成功はコミット件数を使う。再確認は別に採取し、初回の値も残した。</p>'
            + "".join(items))


def mechanism(dev):
    left, right = dev["within-reserve"]
    table_rows = []
    for row in dev["within"]:
        table_rows.append((f'{APPS[row["app"]]} {row["input"]}', row["workers"],
                           f'{row["stamp_ms"]:,} ms × {row["pairs"]}対',
                           fmt(row["speed"]), fmt(row["p99"]), f'{row["left_p99_ns"]:,} → {row["right_p99_ns"]:,}',
                           f'{100*row["success"]:+.3f}'))
    kmeans = one(dev["medians"], candidate="deferred", stage="confirm", app="kmeans")
    return ('<h3>3a の先読みだけを同じ実行ファイルで切り替えた結果</h3>'
            + '<p>3a に診断用のスイッチを加え、同じ実行ファイルのまま版の採取をオフ、オンの順とその逆順で比べた。'
              'オフ側にも反復境界の計算と切替フラグの読取りが残る。ここでの比はオン÷オフ。</p>'
            + table("セル別の方式での追加診断　各対の比と差の中央値",
                    ["アプリ・入力", "人数", "1実行と対数", "処理率比", "p99 比", "p99 中央値（ns）", "成功差 pt"],
                    table_rows)
            + f'<p>Labyrinth 入力1の予約診断1周では、先読みの消費は{left["prefetched"]:,}件から'
              f'{right["prefetched"]:,}件になった。再検証で調べた項目数は{left["revalidate_entries"]:,}件から'
              f'{right["revalidate_entries"]:,}件に減った。</p>'
              f'<p class="note">K-means には先読みを生成する箇所がない。別ビルドでの p99 比 {fmt(kmeans["p99"])} は、'
              'この切替では再現しなかった。別ビルドで関数の大きさや配置も変わったため、'
              '先読みの実行だけでこの差を説明できない。原因の特定や通常構成の判定にはこの診断を使わない。</p>')


def calculator():
    return """<div class="box">
<h3>格子語数を変えて比較する</h3>
<p>競合も重複もなく最後まで進んだ1回の予約について、ログを調べる項目数を計算する。
格子1語ごとに番号、マスク、格子値を各周で読む。先読みは全て当たると仮定する。</p>
<label class="range"><span id="words-label">格子 216 語</span>
<input id="words" class="interactive" hidden type="range" min="1" max="216" value="216" aria-label="予約する格子語数"></label>
<p id="passes" aria-live="polite" class="muted">1周の共有読取は 648 語</p>
<div class="scroll sticky" tabindex="0" role="region" aria-label="再検証と位置照合の理論値">
<table><caption>調べる項目数の理論値</caption><thead><tr><th scope="col">方式</th><th scope="col">1周目の再検証</th>
<th scope="col">2周目の再検証</th><th scope="col">2周目の位置照合</th></tr></thead>
<tbody>
<tr><th scope="row">既定</th><td data-cost="initial">209,628</td><td data-cost="repeated">419,904</td><td data-cost="scans">210,276</td></tr>
<tr><th scope="row">1　選択的な再読</th><td data-cost="initial">209,628</td><td>0</td><td data-cost="scans">210,276</td></tr>
<tr><th scope="row">2　位置の照合</th><td data-cost="initial">209,628</td><td>0</td><td data-cost="hits">648</td></tr>
<tr><th scope="row">3　ループ先読み</th><td data-cost="prefix">945</td><td data-cost="repeated">419,904</td><td data-cost="scans">210,276</td></tr>
<tr><th scope="row">3a　2反復目から先読み</th><td data-cost="deferred">951</td><td data-cost="repeated">419,904</td><td data-cost="scans">210,276</td></tr>
</tbody></table></div>
<p class="note">重複のない場合、2a と 2b の読取項目数は案2と同じ。1周目の位置照合、版の採取、書込み、確定処理は別に数える。
上限216語は容量で、典型的な予約長は下の診断で確認できる。</p>
<div class="scroll sticky" tabindex="0" role="region" aria-label="書込みの探索数">
<table><caption>2b で変わる書込みの探索項目数</caption>
<thead><tr><th scope="col">方式</th><th scope="col">昇順の仮書込み探索</th>
<th scope="col">降順の仮書込み探索</th><th scope="col">書込先と既読の照合</th></tr></thead>
<tbody><tr><th scope="row">既定・案2</th><td data-cost="pending">92,880</td><td data-cost="pending">92,880</td>
<td data-cost="links">70,308</td></tr>
<tr><th scope="row">2b　書込探索を短縮</th><td>0</td><td data-cost="descending">46,440</td>
<td data-cost="writes">216</td></tr></tbody></table></div>
<p class="note">格子番号とマスクの領域が全格子より後にある場合。Labyrinth は同じ語の更新をまとめて昇順に予約する。</p></div>"""


def diagnostics(dev):
    def line(c, side):
        r = one(dev["reserve"], candidate=c, side=side, stamp_ms=150)
        name = NAMES[c] if side == "right" else "既定"
        return (name, f'{r["successful"]} 件', f'{r["median_m"]:g} / {r["max_m"]}',
                *(f'{r[k]:,}' for k in ("slot_entries", "position_hits", "rereads", "revalidate_entries",
                                         "pending_entries", "link_entries", "loop_prepared", "prefetched",
                                         "loop_extensions", "predictions")))
    rows = [line("aa", "left"), *(line(c, "right") for c in
                                 ("selective", "position", "prefetch", "compact", "ordered", "deferred"))]
    return (heading(2, "どの読み取りを減らしたか")
            + """<ol>
<li><strong>選択的な再読</strong>　コンパイラが同じセルを読みそうな箇所を選ぶ。実際に既読なら、記録済みの版を使い、全体の再検証を省く。</li>
<li><strong>位置の照合</strong>　同じ順に読む2ループで、2周目にまずログの予測位置を調べる。セル番号が合えばその版を使い、外れれば通常の探索に戻る。</li>
<li><strong>ループ先読み</strong>　1周目で複数の版を先に採取する。途中で抜け得る場合は最大16語で始め、消費に応じて範囲を倍に広げる。延長ごとに既読集合を一度検査する。</li>
</ol><p>全ての案で仮書込みを優先し、共有値を本体へ返す直前に版とロックを確認する。参考の全再読は既読版の利用を全読取で試す。</p>"""
            + calculator()
            + table("開発用の予約診断　入力1・7ワーカーの1周",
                    ["構成", "成功", "格子語数<br>中央値 / 最大", "位置照合", "予測位置<br>の命中", "既読版<br>の利用",
                     "再検証<br>項目", "仮書込み<br>の探索", "書込先<br>の照合", "版採取", "先読み<br>消費",
                     "延長検証", "間接予測"], rows)
            + '<p class="note">既定は A/A の左側、他は各 A/B の右側。格子語数は成功分だけで、走査と版の計数は'
              '再試行や再探索も含む累計。正しさの確認と経路の利用確認のために別実行しており、各行で実行順や競合は変わる。</p>')


def option(field, title, choices, selected=""):
    values = [f'<option value="{key}"{" selected" if key == selected else ""}>{text}</option>'
              for key, text in choices.items()]
    return f'<label>{title}<select name="{field}"><option value="">全て</option>{"".join(values)}</select></label>'


def filters(data):
    names = {c: NAMES[c] for c in ("aa", *completed(data))}
    return ('<form id="filters" class="box" hidden>'
            + option("comparison", "比較", names, "selective")
            + option("app", "アプリ・負荷", APPS)
            + option("input", "入力", {"0": "入力0", "1": "入力1", "short": "短い取引"})
            + option("method", "版管理", ENGINES)
            + option("workers", "ワーカー数", {str(i): str(i) for i in (1, 3, 5, 7)})
            + option("decision", "判定", OUTCOME)
            + '<button id="clear" type="button">全条件を表示</button></form>'
              '<output id="count" aria-live="polite"></output>')


def matrix_row(data, row):
    app, case = row["app"], row["comparison"]
    actual = trial(data, row)
    inp = "short" if row["input"] is None else str(row["input"])
    title = APPS[app] + ("" if inp == "short" else " " + inp)
    values = dict(comparison=case, app=app, input=inp, method=row["method"],
                  workers=row["workers"], decision=row["decision"])
    attrs = " ".join(f'data-{k}="{escape(str(v))}"' for k, v in values.items())
    role = ' class="primary"' if row["role"] == "primary" else ""
    cells = [f'<th scope="row"{role}>{title}<small class="muted">{NAMES[case]}</small></th>',
             f'<td>{ENGINES[row["method"]]}<br>{row["workers"]}人</td>']
    reasons = []
    for name in LABELS:
        if name not in metrics(row):
            cells.append("<td>—</td>")
            continue
        outcome = row[name+"_status"]
        if outcome != "pass":
            reasons.append(LABELS[name])
        color = " badnum" if outcome == "reject" else ""
        cells.append(f'<td class="metric{color}">{interval(row, name)}</td>')
    if row["accurate"] is False and case != "aa":
        reasons = ["A/A 精度"]
    if row["applied"] is False:
        reasons.append("経路未確認")
    detail = "・".join(reasons) or ("主比較" if row["role"] == "primary" else "")
    cells.append(f'<td>{badge(row["decision"])}<small class="muted">{detail}</small></td>')
    for name in ("rate", "p99_ns"):
        a, b = (fmt(actual[s+"_"+name], 1) for s in ("left", "right"))
        cells.append(f'<td class="metric">{a}<small>→ {b}</small></td>')
    return f'<tr {attrs}>{"".join(cells)}</tr>'


def conditions(data):
    order = {name: i for i, name in enumerate(APPS)}
    rows = sorted(data["decisions"], key=lambda r: (build.COMPARISONS.index(r["comparison"]),
                  r["role"] != "primary", order[r["app"]], r["input"], r["method"], r["workers"]))
    return (heading(3, "全条件の結果")
            + """<p>全条件を完了した A/A と案1について、STAMP 48条件と短い取引12条件を表示する。中央値と括弧内の順位区間は、
各対で先に求めた比または割合の差。成功と試行上限の差はパーセントポイント（pt）。短い取引にはこの2基準を課していない。</p>
<p class="note">右端の2列は既定版と比較対象それぞれの中央値。処理率の単位は業務件数または成功件数毎秒。
A/A は同じ実行ファイルの左右。判定欄に未達または保留の指標を示す。</p>"""
            + filters(data) + """<div id="matrix" class="scroll sticky" tabindex="0" role="region" aria-label="条件別の測定結果">
<table><thead><tr><th scope="col">負荷・入力</th><th scope="col">方式<br>人数</th><th scope="col">処理率比</th>
<th scope="col">p99 比</th><th scope="col">成功差 pt</th><th scope="col">上限差 pt</th><th scope="col">判定</th>
<th scope="col">処理率 / 秒</th><th scope="col">p99 ns</th></tr></thead><tbody>"""
            + "".join(matrix_row(data, row) for row in rows) + "</tbody></table></div>")



def synthetic(data, dev):
    def line(pattern, n):
        rows = {c: one(data["loops"], variant=c, words=n, pattern=pattern) for c in build.VARIANTS}
        return (PATTERNS[pattern], f"{n:,}", fmt(rows["baseline"]["ns"], 1),
                *(fmt(rows[c]["speed"]) for c in CANDIDATES))

    def summary(sizes, title):
        return table(title, ["パターン", "予定語数", "既定 ns", "選択的な再読", "位置の照合", "ループ先読み", "全再読"],
                     [line(p, n) for p in PATTERNS for n in sizes])

    trials = [(NAMES[c], *(fmt(one(dev["loops"], candidate=c, pattern=p, words=1024)["speed"]) for p in PATTERNS))
              for c in TRIALS]
    original = one(data["loops"], variant="prefetch", pattern="early", words=1024)
    late = one(dev["loops"], candidate="deferred", pattern="early", words=1024)
    compact = one(dev["loops"], candidate="compact", pattern="duplicate", words=1024)
    position = one(data["loops"], variant="position", pattern="duplicate", words=1024)
    return (heading(4, "合成した読取列での切り分け")
            + '<p>生成 DSL を1ワーカーで実行し、各構成の順を回転・反転して10回ずつ測った。既定版は1要求の所要時間、'
              '候補は反復ごとの既定版時間÷候補時間の中央値。大きいほど高速。予定語数は1周分で、途中終了では2語だけ読む。</p>'
            + summary([1024], "1周1,024語を予定した場合")
            + '<details><summary>8・64・256語の結果</summary>'
            + summary([8, 64, 256], "短い範囲での速度比") + '</details>'
            + '<p class="note">間接参照はキーとその参照先を順に読む。重複ありでは隣り合うキーの参照先が同じになる。'
              '返り値と計数は計時とは別に検算し、これらの速度比は正式な採否に使っていない。</p>'
            + table("追加試作　各ソースの既定版に対する速度比、1,024語・6対",
                    ["構成", *PATTERNS.values()], trials)
            + f'<ul><li>2a では重複に出会った後に次の位置を補正した。位置の命中は案2の{position["position_hits"]}件から'
              f'{compact["position_hits"]}件に増え、再検証は{position["revalidate_entries"]:,}項目から'
              f'{compact["revalidate_entries"]:,}項目になった。Labyrinth は同じ格子語の更新をまとめるため、'
              'この重複を含まない。</li>'
              '<li>2b は書込みで既読位置を照合し、記録済みの最大セル番号より後なら仮書込みの探索を省く。'
              '上表の読取専用の負荷ではこの短縮を測れない。予約の診断と昇順・降順の走査数で別途検査した。</li>'
              f'<li>3a は2反復目に進むまで先読みしない。初回で終了するときは、案3で{original["loop_prepared"]}語あった'
              f'版の採取が{late["loop_prepared"]}語になった。所要時間の中央値は案3で{original["ns"]:.1f} ns、'
              f'3a で{late["right_ns"]:.1f} ns。3a の既定版は{late["left_ns"]:.1f} ns だった。</li></ul>')


def resources(data):
    keys = ("store", "scratch", "touched", "text")
    ratios, sizes = [], []
    for c in CANDIDATES:
        def peak(key):
            source = data["code"] if key == "text" else data["footprint"] + data["generated"]
            return max(row[key+"_bytes_ratio"] for row in source if row["variant"] == c)
        peaks = [peak(key) for key in keys]
        ratios.append((NAMES[c], *(fmt(value, 4) for value in peaks),
                       "範囲内" if max(peaks) <= 1.10 else "超過"))
    for variant in build.VARIANTS:
        s = one(data["code"], program="stm-bench", variant=variant)
        search = one(data["code"], program="ss_search", variant=variant)
        sizes.append((NAMES.get(variant, "既定"), f'{s["text_bytes"]:,}', f'{search["text_bytes"]:,}',
                      *(f'{one(data["generated"], variant=variant, pattern=p)["touched_bytes"]:,}'
                        for p in ("single", "twice", "gather", "early"))))
    return (heading(5, "作業領域と実行コード")
            + '<p>共有ストアとワーカー別の作業領域を分け、スタックは2種類の塗りつぶしで触れた深さの大きい方を採った。'
              'SPI の8条件と生成 DSL の4条件で同じ条件同士の比を求め、各列の最大値を示す。'
              'この資源測定は当初の5構成を対象とし、追加試作は対象外とした。</p>'
            + table("既定版に対する最大比　目標は各1.10倍以内", ["候補", "共有ストア", "作業領域", "スタック", ".text", "目標"], ratios)
            + table("実行コードと生成 DSL のスタック高水位（B）",
                    ["構成", "STAMP<br>.text", "ss_search<br>.text", "1周", "2周", "間接2周", "最終反復<br>で終了"], sizes)
            + '<p class="note">スタックは指定した呼出しで観測した値。アプリ全体の最大値や予約量は保証しない。'
              '実行コードはリンクされたプログラム全体の .text。メモリ使用量と実行ファイル全体の寸法は別項目として保存した。</p>')


def method(meta, data):
    n = meta["pairs"]
    count = sum(r["accurate"] for r in data["precision-12"])
    final = sum(r["accurate"] for r in data["decisions"] if r["comparison"] == "aa")
    totals = sum(r["short"]+r["stamp"] for r in data["stages"])
    retries = sum(r["clock_retries"]+r["stamp_failures"] for r in data["stages"])
    extended = "全条件を24対まで延長した。" if n == 24 else "全条件を12対で確定した。"
    a, b = (7, 18) if n == 24 else (3, 10)
    items = []
    for r in data["environment"]:
        temps = [r[f"tctl_{k}_mC"] for k in ("min", "max")]
        temp = "—" if None in temps else " – ".join(f"{t/1000:.1f}" for t in temps)
        items.append((NAMES[r["comparison"]], "STAMP" if r["suite"] == "stamp" else "短い取引",
                      r["windows"], f'{r["processes"]:,}', temp, f'{r["pswpin"]:,} / {r["pswpout"]:,}',
                      f'{r["worker_device_irqs"]:,}'))
    links = " ".join(f'<a href="{BASE}/data/{name}.csv">{escape(label)}</a>' for name, label in FILES.items())
    extra = {"position.csv": "案2の途中集計", "position-reserve.csv": "案2の予約診断",
             "position.json": "案2の集計情報", "screen/runs.csv": "開発用の実行一覧",
             "screen/pairs.csv": "対ごとの観測", "screen/medians.csv": "条件別の中央値",
             "screen/reserve.csv": "開発用の予約診断", "screen/loops.csv": "試作の合成負荷",
             "screen/screen.json": "開発用の集計情報", "ordered-probe.csv": "書込みの探索数",
             "dev-layout.csv": "試作の関数配置",
             "within.patch": "3a の診断スイッチ", "within/pairs.csv": "同一バイナリの比較",
             "within/reserve.csv": "切替時の予約診断", "within/within.json": "切替と実行ファイルの記録",
             **{name+".patch": NAMES[name]+"の差分" for name in ("compact", "ordered", "deferred")}}
    extra_links = " ".join(f'<a href="{BASE}/supplement/{path}">{label}</a>' for path, label in extra.items())
    precision = one(data["decisions"], comparison="aa", app="labyrinth", input=1, method="ss", workers=7)
    return (heading(6, "測定条件と再現性")
            + f"""<p>同じバイナリ同士の A/A で最初の12対を調べ、60条件中{count}条件が全基準に収まった。
{extended} 最終的に{final}条件で精度を確認した。主比較の A/A は処理率比 {interval(precision, "speed")}、
p99 比 {interval(precision, "p99")}。</p>
<ul class="rules">
<li>各条件で左右を隣接させ、順序を対ごとに反転した。1比較60条件で処理率と遅延を別に測り、完了した{len(data["stages"])}比較で計{totals:,}件の有効な実行を得た。時計による対の再測定は{retries}件。</li>
<li>STAMP は4アプリ、2入力、1・3・5・7ワーカーで各モード2秒。Labyrinth と K-means では版共有も測った。短い取引は3種、2方式、1・7ワーカー、1人20万要求。無線と配送は対象外。</li>
<li>主比較は処理率比の下限1.05以上、残る59条件と A/A は0.97以上。全条件で p99 比の上限1.05以下。STAMP では業務成功割合の差の下限が−1 pt 以上、試行上限到達率の差の上限が+1 pt 以下。</li>
<li>条件ごとの順位区間は{n}対の昇順{a}〜{b}番。対数固定で各対が独立し共通の中央値を持つ仮定で公称被覆率は95%以上。対数選択と多重比較の補正は行っていない。固定入力の反復は入力の多様性を増やさない。</li>
<li>各区間が基準を満たせば合格。A/A 精度を確認できた条件で区間全体が外れれば見送り。基準をまたぐ場合、精度不足、必要な診断の欠落や分母ゼロは保留。判定には丸める前の値を使った。</li>
</ul>
<details><summary>HX90 の測定区間と環境記録</summary>
<p>同一起動、制御 CPU 0、ワーカー CPU 2〜14 の偶数、SMT 無効、3.2 GHz 固定、HPET。
64ビット版、SeqCst、試行上限は初回込み8。区間の前後で構成を照合し、採用した実行の時間の重なりを検査した。</p>"""
            + table("区間境界での温度と累積値の差", ["比較", "対象", "区間", "実行数", "Tctl °C", "入 / 出 ページ", "機器 IRQ"], items)
            + '<p class="note">スワップは機械全体の累計差、機器割込みは測定コアの合計。境界の記録だけでは一時的な変動を全て検出できない。</p></details>'
            + f'<h3>集計表と測定記録</h3><p class="files">{links}</p>'
              f'<p class="files"><a href="{BASE}/data/summary.json">集計表のハッシュ</a>'
              f'<a href="{BASE}/supplement/sites.csv">生成された読取箇所</a>'
              f'<a href="{BASE}/supplement/layout.csv">関数の寸法と配置</a>'
              f'<a href="{BASE}/verification.md">検証記録</a><a href="{BASE}/README.md">再現手順</a></p>'
              f'<h3>開発中の比較と追加試作</h3><p class="files"><a href="{BASE}/screening.md">選別の手順</a>'
              f'{extra_links}</p>')


def render(meta, data, summary, interpretation):
    style, script = ((HERE/f"report.{suffix}").read_text() for suffix in ("css", "js"))
    dev = development(meta)
    sections = [("main", "主比較", screening(data, dev) + selection(data, dev)
                 + overview(data) + interpretation + mechanism(dev) + watched(dev)),
                ("costs", "読取の内訳", diagnostics(dev)),
                ("conditions", "全条件", conditions(data)), ("synthetic", "合成負荷", synthetic(data, dev)),
                ("resources", "資源", resources(data)), ("method", "測定条件", method(meta, data))]
    nav = "".join(f'<a href="#{anchor}">{title}</a>' for anchor, title, _ in sections)
    body = "\n".join(f'<section id="{anchor}">{content}</section>' for anchor, _, content in sections)
    return f"""<!doctype html>
<html lang="ja"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>SS-STM の再読とループ先読み | EffectSTM</title>
<style>{style}</style></head>
<body><a class="skip" href="#main">主比較へ</a>
<header><div class="wrap">
<div class="mast"><span class="brand">EffectSTM</span><span class="run">HX90　/　{escape(meta["run"])}</span>
<a href="local_search_optimization.html">前回の結果へ</a></div>
<h1><span class="eyebrow">SS-STM　/　STAMP　+　SHORT TRANSACTIONS</span>再読とループ先読みの効果</h1>
<p>{escape(summary)}</p></div></header>
<nav aria-label="目次"><div class="wrap">{nav}</div></nav>
<main>{body}</main>
<footer><div class="wrap footline"><span>EffectSTM　/　SS-STM</span><a href="../plan/reread_optimization.md">設計と計算量</a>
<a href="{BASE}/protocol.md">事前に決めた判定条件</a><a href="#main">主比較に戻る ↑</a></div></footer>
<script>{script}</script></body></html>
"""



def breakdown(data):
    def line(app, n):
        def result(case):
            selected = [r["decision"] for r in data["decisions"] if r["comparison"] == case and r["app"] == app]
            counts = [selected.count(k) for k in ("pass", "hold", "reject")]
            assert sum(counts) == n
            last = f'<span class="badnum">{counts[2]}</span>' if counts[2] else "0"
            return f'{counts[0]} / {counts[1]} / {last}'
        return (APPS[app], n, *(result(c) for c in completed(data)))

    rows = [line(app, sum(r["comparison"] == "aa" and r["app"] == app for r in data["decisions"])) for app in APPS]
    return ('<details><summary>アプリ・負荷ごとの合格、保留、見送りの件数</summary>'
            + table("条件数と内訳　合格 / 保留 / 見送り", ["対象", "条件数", *[NAMES[c] for c in completed(data)]], rows)
            + '<p class="note">入力0・1と並列度を別条件として数える。Labyrinth と K-means、短い取引では版共有の条件も含む。</p></details>')


def explain(data):
    speed = primary(data, "selective")["speed_median"]
    rejected = one(data["verdict"], comparison="selective")["rejected"]
    summary = (f'Labyrinth の入力1・7ワーカーでは、選択的な再読で処理率が既定版の{fmt(speed)}倍になった。'
               f'全60条件のうち{rejected}条件で回帰したため、既定の動作は維持した。'
               '位置照合、ループ先読みと追加の3試作は、開発用の測定で効果と弱点を調べた。')
    message = ('<p class="callout">同じセルの再読を扱う1と2、初読を扱う3は単独で比較した。'
               '各案が作用しない取引でも、関数の配置やインライン展開の違いは残り得る。'
               'この比較から特定の機械語命令や配置だけの効果は分離できない。</p>')
    return summary, message + breakdown(data)


def generate(source=DATA):
    meta, data = read(source)
    return render(meta, data, *explain(data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", type=Path, default=DATA)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    html = generate(args.data)
    args.out.write_text(html, encoding="utf8")


if __name__ == "__main__":
    main()
