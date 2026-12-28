"""Build the offline Japanese report from the checked, condition-level CSVs."""
import argparse
from collections import Counter
import csv
import hashlib
from html import escape
import io
import json
import math
from pathlib import Path
import re

from ..records import decode, require, unseal
from . import figures, stats, tables
from .figures import CANDIDATES, OUTCOME, badge, ci, fmt, name

HERE = Path(__file__).parent
PUBLISHED_RUN = "local-opt-03"
FILES = tables.FILES
NAMES = tables.NAMES
METRICS = {"speed": "速度比", "p99": "p99 比", "success": "成功割合の差", "limit": "上限到達率の差"}


def typed(value):
    if value == "":
        return None
    if re.fullmatch(r"-?\d{1,18}", value):
        return int(value)
    if re.fullmatch(r"-?\d+(?:\.\d+)?(?:e[-+]?\d+)?", value) and len(value) < 32:
        x = float(value)
        require(math.isfinite(x), "non-finite observation")
        return x
    return value


def read(source):
    meta = unseal(decode((source/"summary.json").read_bytes()))
    require(meta["tables"].keys() == FILES.keys(), "incomplete report manifest")
    data = {}
    for key, (size, _) in FILES.items():
        raw = (source/f"{key}.csv").read_bytes()
        require(hashlib.sha256(raw).hexdigest() == meta["tables"][key], f"changed CSV for {key}")
        with io.StringIO(raw.decode("utf-8"), newline="") as fp:
            reader = csv.DictReader(fp)
            require(reader.fieldnames and len(set(reader.fieldnames)) == len(reader.fieldnames), "duplicate header")
            rows = []
            for r in reader:
                require(None not in r and None not in r.values(), "incomplete CSV row")
                rows.append({k: typed(v) for k, v in r.items()})
        require(len(rows) == size, f"wrong size for {key}")
        data[key] = rows
    require({r["run"] for r in data["artifacts"]} == {meta["run"]} and
            {r["pairs"] for r in data["stages"]} == {meta["pairs"]}, "different report run")
    return data


def validate(data):
    n = stats.required_pairs(data["precision-12"])
    for key in ("decisions", "stamp", "short", "stages", "sensitivity"):
        require({r["pairs"] for r in data[key]} == {n}, "pair count differs")
    stats.check_conditions(data["sensitivity"], stats.STAMP)
    for comparison in ("aa", "reread", "index"):
        for table, expected in (("stamp", stats.STAMP), ("short", stats.SHORT), ("decisions", stats.CONDITIONS)):
            subset = [r for r in data[table] if r["comparison"] == comparison]
            stats.check_conditions(subset, expected)
        stage = one(data["stages"], comparison=comparison)
        require(stage["stamp"] == n*4*len(stats.STAMP) and stage["short"] == n*4*len(stats.SHORT),
                "inconsistent sample sizes")
    baseline = {stats.identity(r): r for r in data["decisions"] if r["comparison"] == "aa"}
    for r in data["precision-12"] + list(baseline.values()):
        checks = stats.precision_checks(r)
        require(r["role"] == "precision" and r["decision"] == stats.combine(checks.values())
                and r["accurate"] == str(stats.precision(r)) and all(r[k] == v for k, v in checks.items()),
                "wrong A/A precision")
    for r in data["sensitivity"]:
        require(r["original_accurate"] == baseline[stats.identity(r)]["accurate"]
                and r["accurate"] == str(stats.precision(r)), "wrong supplemental precision")
    for d in data["decisions"]:
        measured = trial(data, d)
        fields = [k+"_"+suffix for k in stats.metrics(d) for suffix in stats.FIELDS]
        require(all(measured[field] == d[field] for field in fields), "decision differs from measurements")
        c = d["comparison"]
        if c == "aa":
            continue
        applied = True
        if stats.primary(d, c):
            probe = one(data["reserve"], comparison=c, engine=d["method"], side="right")
            keys = ("rereads",) if c == "reread" else ("slot_filtered", "group_filtered", "slot_hints", "group_hints")
            applied = all(probe[k] > 0 for k in keys)
        expected = stats.decide(baseline[stats.identity(d)], measured, c, applied)
        require(all(d[k] == (str(v) if isinstance(v, bool) else v) for k, v in expected.items()),
                "inconsistent condition decision")
    for candidate in CANDIDATES:
        result = one(data["verdict"], comparison=candidate)
        decisions = [d for d in data["decisions"] if d["comparison"] == candidate and d["decision"]]
        states = Counter(row["decision"] for row in decisions)
        require(len(stats.CONDITIONS) == len(decisions) == result["required"] and
                [states[k] for k in ("pass", "reject", "hold")] ==
                [result[k] for k in ("passed", "rejected", "held")], "incorrect verdict totals")
        verdict = stats.combine(states)
        ratios = []
        for metric in ("scratch_bytes", "store_bytes", "touched_bytes", "text_bytes"):
            source = "code" if metric == "text_bytes" else "footprint"
            key = metric+"_ratio"
            peak = max(r[key] for r in data[source] if r["variant"] == candidate)
            require(peak == result["max_"+key], "wrong resource peak")
            ratios.append(peak)
        within = max(ratios) <= 1.10
        require(result["within_resource_target"] == str(within), "wrong resource target")
        if not within and verdict == "pass":
            verdict = "hold"
        require(result["decision"] == verdict, "incorrect adoption decision")
    return n


def one(rows, **criteria):
    [found] = [row for row in rows if all(row[k] == v for k, v in criteria.items())]
    return found


def trial(data, decision):
    fields = ("comparison", *stats.KEY)
    return one(data[decision["suite"]], **{k: decision[k] for k in fields})


def title(index, text):
    return f'<h2><span class="tag">{index:02d}</span>{text}</h2>'


def table(label, fields, values):
    head = ''.join(f'<th scope="col">{escape(f)}</th>' for f in fields)
    body = []
    for cells in values:
        require(len(cells) == len(fields), "invalid table")
        row = "".join(f'<td>{escape(str(v))}</td>' for v in cells)
        body.append(f'<tr>{row}</tr>')
    return (f'<div class="scroll" tabindex="0" role="region" aria-label="{escape(label)}">'
            f'<table aria-label="{escape(label)}"><thead><tr>{head}</tr></thead>'
            f'<tbody>{"".join(body)}</tbody></table></div>')


def explorer(key):
    return (f'<div class="explorer" id="{key}-view"></div>'
            f'<a class="section-link" href="../bench/applications/optimization/data/{key}.csv">'
            f'{escape(FILES[key][1])}の CSV ↗</a>')


def hero(data, n):
    chosen = [CANDIDATES[r["comparison"]] for r in data["verdict"] if r["decision"] == "pass"]
    if not chosen:
        answer = "両案とも、今回の全基準を満たすには至らなかった。"
    elif len(chosen) == 1:
        answer = chosen[0]+"が今回の全基準を満たした。"
    else:
        answer = "両案が今回の全基準を満たした。"
    labels = ''.join(f'<div><b>{CANDIDATES[r["comparison"]]}</b>{badge(r["decision"])}</div>'
                     for r in data["verdict"])
    meta = one(data["artifacts"], comparison="aa")
    primary = [r for r in data["decisions"] if r["role"] == "primary"]

    def ratio(**key):
        value = one(primary, **key)["speed_median"]
        return fmt(value)+"倍" if value is not None else "欠測"

    cell = ratio(app="labyrinth", method="ss")
    grouped = ratio(app="labyrinth", method="ss-grouped")
    return f"""<a href="#main" class="skip">本文へ</a>
    <header><div><div>
    <div class="kicker">EffectSTM　/　HX90　/　{escape(meta["run"])}</div>
    <h1>SS-STM と <span>STAMP 4本の実測</span></h1>
    <p><b>{answer}</b> Labyrinth の入力1を7人で実行したときの処理率比は、
    再読案で {cell}、索引案で {grouped}。各案を同じ版管理方式の現行版と比べた。</p></div>
    <div class="key">{labels}<small>同一条件で左右を交互に {n} 対　·　64ビット版</small></div></div></header>
    <nav aria-label="目次"><div>
    <a href="#findings">主比較</a><a href="#decision">判定の根拠</a>
    <a href="#stamp">STAMP 全条件</a><a href="#reserve">経路の予約</a>
    <a href="#short">短い取引</a><a href="#controls">合成読取</a><a href="#resources">資源</a>
    <a href="#evidence">記録</a></div></nav>"""


def primary(data):
    decisions = data["decisions"]
    major = [one(decisions, comparison=c, role="primary") for c in CANDIDATES]
    aa = {(r["app"], r["input"], r["method"]): r for r in decisions
          if r["comparison"] == "aa" and r["app"] == "labyrinth" and r["workers"] == 7 and r["input"] == 1}
    values = []
    for d in major:
        row = trial(data, d)
        values.append((NAMES[d["comparison"]], name(d), fmt(row["left_rate"], 2), fmt(row["right_rate"], 2),
                       ci(d, "speed"), ci(d, "p99"), NAMES[d["applied"]]))
    cards = []
    for candidate in CANDIDATES:
        verdict = one(data["verdict"], comparison=candidate)
        rows = [r for r in major if r["comparison"] == candidate]
        notes = []
        for r in rows:
            if r["applied"] != "True":
                reason = "診断で適用を確認できず"
            elif r["accurate"] != "True":
                reason = "A/A の精度不足"
            elif r["decision"] == "pass":
                reason = "主比較の基準を満たした"
            else:
                reason = "・".join(label for key, label in METRICS.items()
                    if r[key+"_status"] == r["decision"])
                reason += "が基準外" if r["decision"] == "reject" else "の区間を判定できず"
            notes.append(f'<li><b>{name(r)}</b>　{reason}</li>')
        cards.append(f"""<article><h3>{CANDIDATES[candidate]}{badge(verdict["decision"])}</h3>
            <div class="method"><span>必須 {verdict['required']} 件</span><span>合格 {verdict['passed']}</span>
            <span>保留 {verdict['held']}</span><span>見送り {verdict['rejected']}</span></div>
            <ul>{''.join(notes)}</ul></article>""")
    headings = ["試作", "主比較", "現行 件/秒", "候補 件/秒", "速度比", "p99 比", "適用確認"]
    scope = ("初回 A/A 中に対象を STAMP と短い取引に絞った。"
             if one(data["artifacts"], comparison="aa")["run"] == PUBLISHED_RUN else
             "対象は STAMP と短い取引。")
    return f"""<section id="findings">{title(1, '経路探索を含む Labyrinth は速くなったか')}
    <p>セル別版では同じ語を再読する際に読取集合全体の再検証を省く。
    版共有版では長いログを探索するときに、論理セルと版の代表の索引を使う。
    どちらも予約で同じ語を2周読むため、探索や再探索を含む処理率で改善を調べた。</p>
    <p>主比較は入力1・7人の各方式。速度比の信頼区間の下限に <strong>1.05 倍以上</strong>を求めた。
    他の47条件と短い取引12条件では回帰も検査した。</p>
    <div class="cards">{''.join(cards)}</div>
    {figures.forest(major, aa)}
    {table('主比較の両側の実測値と対内の比', headings, values)}
    <p class="muted">各側の値は反復の中央値。速度比は候補処理率÷現行処理率で、大きいほど高速。
    p99 比は候補÷現行で、小さいほどよい。比は対ごとに計算してから中央値を取った。角括弧は中央値の信頼区間。</p>
    <aside class="note"><b>今回の判定範囲</b>　{scope}
    無線・配送は全ての判定と集計から除外した。汎用採用には当初これら別分野での改善も求めていたため、
    今回の結論はこの60条件に限る。両案とも既定では無効。
    <a href="../bench/applications/optimization/scope.md">判定条件</a></aside>
    </section>"""


def condition_name(row):
    spec = f'入力{row["input"]} ' if row["suite"] == "stamp" else ""
    return f'{NAMES.get(row["app"], row["app"])} {spec}{NAMES[row["method"]]} {row["workers"]}人'


def failed_checks(rows, status):
    """Separate failure of a criterion from a lack of precision in the reference."""
    cells = []
    for r in rows:
        if r["decision"] != status:
            continue
        for k in stats.metrics(r):
            if r[k+"_status"] != status:
                continue
            direction, target = stats.GUARDS[k]
            if r["role"] == "primary" and k == "speed":
                target = 1.05
            unit = " pt" if k in ("success", "limit") else ""
            scale = 100 if unit else 1
            threshold = f'{target*scale:g}{unit}' + ("以上" if direction == ">=" else "以下")
            cells.append((NAMES[r["comparison"]], condition_name(r), METRICS[k], threshold, ci(r, k, scale)+unit))
    return cells


def decision(data, n):
    rows = data["decisions"]
    first = sum(d["decision"] == "pass" for d in data["precision-12"])
    final = sum(d["decision"] == "pass" and d["comparison"] == "aa" for d in rows)
    ranks = stats.RANK[n]
    coverage = 1-2*sum(math.comb(n, i) for i in range(ranks))/2**n
    observed = []
    for candidate in CANDIDATES:
        for family in ("stamp", "short"):
            tests = [r for r in rows if r["comparison"] == candidate and r["suite"] == family
                     and r["role"] == "regression"]
            totals = Counter(r["decision"] for r in tests)
            for metric, function, label in (("speed", min, "最小速度比"), ("p99", max, "最大 p99 比")):
                values = [r for r in tests if r[metric+"_median"] is not None]
                if not values:
                    continue
                r = function(values, key=lambda t: t[metric+"_median"])
                observed.append((NAMES[candidate], "STAMP" if family == "stamp" else "短い取引",
                                 f'{totals["pass"]} / {totals["hold"]} / {totals["reject"]}', label,
                                 condition_name(r), ci(r, metric), OUTCOME[r["decision"]]))
    # Precision is a per-condition guard. Extreme values can still be inconclusive.
    ext = table("回帰条件の中央値の極値", ["試作", "対象", "合格 / 保留 / 見送り", "指標", "条件", "比", "判定"], observed)
    fields = ["比較", "条件", "指標", "基準", "中央値と区間"]
    rejected = failed_checks(rows, "reject")
    inactive = []
    for candidate in CANDIDATES:
        misses = [r for r in rows if r["comparison"] == candidate and r["decision"] == "reject"]
        # The short probes use R=16, W=8. The index is off at that capacity.
        unused = sum((trial(data, r)["right_setting"] == "none" if r["suite"] == "stamp"
                      else candidate == "index" or r["method"] != "ss") for r in misses)
        inactive.append(f'{NAMES[candidate]}案は{len(misses)}件中{unused}件')
    failures = ('<h3>見送りの根拠となった指標</h3>'
                '<p>同じ条件で複数の指標が基準を外れた場合は、指標ごとに示す。</p>' +
                table("精度を確認し、区間全体が基準を外れた指標", fields, rejected)) if rejected else ""
    precision = []
    samples = [(12, data["precision-12"])]
    if n > 12:
        samples.append((n, rows))
    for count, sample in samples:
        misses = failed_checks([r for r in sample if r["comparison"] == "aa"], "hold")
        if misses:
            text = f"{count}対で精度を確認できなかった指標"
            precision.append(f'<details><summary>{text}</summary>{table(text, fields, misses)}</details>')
    return f"""<section id="decision">{title(2, '同じ実行ファイルで精度を確かめる')}
    <p>初回12対の A/A で許容幅を確認できたのは <b>{first} / 60 条件</b>。
    事前の規則に従って全比較を{n}対とし、最終 A/A では <b>{final} / 60 条件</b> が合格した。
    主比較を含め、A/A の精度が足りない条件は保留した。</p>
    {''.join(precision)}
    <div class="note"><b>判定規則</b>　主比較の速度比は1.05以上、回帰と A/A は0.97以上。全てで p99 比は1.05以下。
    STAMP は業務の成功割合の差が−1ポイント以上、試行上限到達率の差が+1ポイント以下。
    精度を確認できた条件で区間全体が基準の外なら見送り、境界をまたぐ場合や欠測は保留。
    主比較は診断で最適化の適用も確認する。回帰については変更経路を通らない条件も判定する。
    一つでも見送りがあれば候補を見送り、残りに保留があれば候補を保留する。</div>
    <p>両端は昇順の{ranks}番と{n+1-ranks}番。対数を{n}に固定し、独立で共通の中央値を持つ対と
    連続分布を仮定した場合の公称被覆率は{coverage*100:.2f}%。A/A の追測判断を含む被覆率や全条件での
    同時被覆率は保証しない。多重比較補正は行わない。条件間の平均は取らず、
    遅延の標本は反復間で連結しない。判定は表示用の丸め前に行った。</p>
    {failures}
    <p>見送りのうち、当該方式・容量で変更が無効だった条件は{"、".join(inactive)}。
    回帰検査には実行ファイル全体の影響も含まれる。こうした差から、再読の省略や表の探索そのものに
    費用がかかったとは説明できない。<a href="#inactive">実効設定と復元の影響</a>も確認した。</p>
    <h3>回帰条件で最も低い速度比と最も高い遅延比</h3>
    {ext}<p class="muted">各候補の主比較を除く。件数は同じ対象の回帰条件全体で、最も悪い中央値を示した条件の
    判定を右端に示す。処理率と遅延では該当条件が異なる場合がある。</p>
    <h3>判定を条件ごとに確認</h3>
    <p class="muted">表の見出しで並べ替えができる。比較の左は現行、右は選択した構成。A/A は両側とも現行。
    「—」は対象外または欠測。</p>
    {explorer("decisions")}</section>"""


def stamp_results(data):
    main, normalized = [], []
    for candidate, method in (("reread", "ss"), ("index", "ss-grouped")):
        r = one(data["stamp"], comparison=candidate, app="labyrinth", input=1, workers=7, method=method)
        def change(field, digits, scale=1):
            values = (r[side+"_"+field] for side in ("left", "right"))
            return " → ".join(fmt(v*scale if v is not None else None, digits) for v in values)
        normalized.append((NAMES[candidate], change("reroutes_per_unit", 3), change("calls_per_unit", 2),
                           change("conflict_fraction", 2, 100), change("reset_ns", 2, 1e-6),
                           ci(r, "completed_speed")))
        for side, variant in (("left", "現行"), ("right", "候補")):
            main.append((NAMES[candidate], variant, NAMES[method], fmt(r[side+"_rate"], 2),
                         fmt(r[side+"_completed_round_rate"], 2), fmt(r[side+"_detail_searches"], 1),
                         fmt(r[side+"_detail_reroutes"], 1), fmt(r[side+"_conflicts"], 1),
                         fmt(r[side+"_retries"], 1), fmt(r[side+"_limits"], 1), fmt(r[side+"_p99_ns"], 1)))
    fields = ["比較", "側", "方式", "件/秒", "復元除外 件/秒", "探索", "再探索", "競合", "再試行", "上限", "p99 ns"]
    per_unit = ["比較", "再探索/件", "呼出し/件", "競合率 %", "総復元時間 ms", "復元を除く完了周の速度比"]
    control = one(data["stamp"], comparison="index", app="intruder", input=0, method="ss", workers=1)
    layout = ""
    if one(data["artifacts"], comparison="aa")["run"] == PUBLISHED_RUN:
        layout = ('<a href="../bench/applications/optimization/verification.md#実効設定と実行ファイルの差">'
                  '実行ファイルの検査</a>では、復元を含む呼出し経路のコードの大きさや配置に差があった。')
    return f"""<section id="stamp">{title(3, 'STAMP 4本の全工程での効果')}
    <p>Vacation、Intruder、Labyrinth、K-means の4本にはセル別を、後者2本には版共有も用いた。
    2入力、1・3・5・7人を組み合わせて48条件。各対の処理率と全件遅延は別々に2秒ずつ測定した。
    固定入力の Labyrinth と K-means では seed 違いも同じ入力の反復として扱う。</p>
    <h3>Labyrinth 入力1・7人</h3>
    {table("探索と再探索を含むアプリ全体", fields, main)}
    <p class="muted">同期と復元を含む実効処理率を採否に使った。復元を除いた処理率は完了した周だけで計算。
    探索、再探索などは各処理率試行の件数の中央値。再探索には期限後に完了した処理も含む。
    配線の再探索と STM 内での再試行は別々に数える。</p>
    <h3>取引の p99 と全体の処理率が違う動きをする理由</h3>
    <p>配線候補が通らないと、<a href="../crates/stm-bench/src/stamp/labyrinth.rs#L437">格子のコピーと経路探索</a>を
    やり直す。p99 は1回の取引呼出しの遅延を示す。配線1件を終えるまでの呼出し回数や、
    取引外で行う探索の長さはこの値からは分からない。</p>
    {table("現行から候補への業務量と復元の変化", per_unit, normalized)}
    <p class="muted">矢印は現行から候補への変化。再探索と呼出しは処理率試行ごとに業務件数で割ってから
    中央値を取った。期限の後まで続いた再探索も分子に入るため、1件あたりの参考値である。
    総復元時間は2秒の試行中に復元に費やした時間の合計。補助指標だけから因果関係は特定できない。</p>
    <h3 id="inactive">変更が無効な条件での回帰</h3>
    <p>再読案の設定が有効なのはセル別版、索引案では Labyrinth の版共有版だけだった。
    「実効設定と復元の影響」の設定は最適化を使えることを示す。実際に適用した回数は主比較で別途調べた。</p>
    <p>例えば索引案の Intruder 入力0・セル別・1人では、全体の速度比は {ci(control, "speed")}、
    復元を除いた完了周では {ci(control, "completed_speed")}、
    総復元時間比は {ci(control, "reset_ratio")} だった。1周の復元は {control["reset_calls"]:,} 呼出し。{layout}</p>
    {figures.comparisons(data["decisions"])}
    <h3>入力と方式別に比較</h3>
    <p>業務の成功割合は成功件数÷業務件数、競合率は競合数÷試行数、上限到達率は上限到達数÷取引呼出数。
    p99 は復元を除く全取引呼出しを数え、99%の順位を含むヒストグラム階級の上端と実測最大値の小さい方を使う。
    各側の階級への切り上げは3.125%未満。割合の差は右側から現行を引いたポイント数で示す。</p>
    {explorer("stamp")}</section>"""


def reserve(data):
    evidence = [one(data["reserve"], comparison=c, side="right", engine=m)
                for c, m in (("reread", "ss"), ("index", "ss-grouped"))]
    rows = []
    for r in data["reserve"]:
        if r["comparison"] == "aa":
            continue
        rows.append((NAMES[r["comparison"]], "現行" if r["side"] == "left" else "候補",
                     NAMES[r["engine"]], r["successful"], r["reroutes"], r["rereads"], r["slot_filtered"],
                     r["group_filtered"], r["slot_hints"], r["group_hints"]))
    fields = ["比較", "側", "方式", "成功", "再探索", "再読省略", "論理 不在", "代表 不在", "論理 命中", "代表 命中"]
    model = [(NAMES[r["engine"]], r["successful"], f'{r["linear_total"]:,}', f'{r["slot_only_total"]:,}',
              f'{r["checked_total"]:,}', f'{r["both_hint_bytes"]:,}') for r in data["position"]]
    observed = "、".join(f'{NAMES[r["comparison"]]}案が中央値{3*r["median_m"]:g}語・最大{3*r["max_m"]}語'
                        for r in evidence)
    return f"""<section id="reserve">{title(4, '配線予約で実際に使ったログ長')}
    <p>48×48×3の格子に64経路を配線する。成功した <code>reserve</code> が異なる m 語の格子を変更する場合、
    候補2語と格子1語の計3m語を同順に2周読む。容量648語は m=216 の上限である。</p>
    {figures.distribution(evidence)}
    <p>成功時の1周あたりの読取は、{observed}。
    取引が確保した容量と実際に読む語数には開きがあった。</p>
    {table("全 reserve 試行における経路の適用回数", fields, rows)}
    <p class="muted">不在は大きな表で探索を省いた回数。命中は位置ヒントの照合が通った回数。
    この計数には予熱を除く1周の全予約を含む。成功した経路の度数に加え、再探索や失敗した試行でも
    最適化の適用を数える。処理率は別の実行で測った。</p>
    <details><summary>案Aの検討　前のループから位置を渡せる場合</summary>
    <p>実測のハッシュ表に加え、同じ範囲を2周するループで位置を渡せた場合を検討した。
    Labyrinth で成功した予約の2周目に限り、既読位置を照合するときの比較件数をモデル化した。</p>
    {table("案Aの走査項目数モデル", ["方式", "成功数", "線形探索", "論理位置のみ", "全位置", "全位置の配列 B/人"], model)}
    <p>A/A 左側の m の実測度数を使用。全ての位置が正しいとき、論理ログの線形比較は
    3m(3m+1)/2 件から3m件になる。版共有では代表の確認も必要で、候補4組で1版、格子は1語1版として数えた。
    有効長と番号が一致しなければ線形探索に戻す。初期化・保存、他の処理、失敗試行を除く件数の試算で、
    コンパイラに新しい最適化を組み込んだ性能測定はしていない。</p></details></section>"""


def short():
    return f"""<section id="short">{title(5, '短い取引と競合が集中する更新')}
    <p>8語の読取、別々の語の増分、全員が同じ語を増やす負荷を1・7人で比較した。
    各人20万要求、1,024セル、容量 R=16、W=8。セル別と恒等表を使う版共有版を測定し、
    成功数、競合数、最終状態を照合した。成功毎秒と全要求 p99 は別実行で測った。
    ここでは全要求の遅延から99%の順位を直接選んだ。</p>
    {explorer("short")}</section>"""


def controls():
    return f"""<section id="controls">{title(6, '容量が大きくても実読が少ない場合')}
    <p>判定用入力の測定前に、合成した読取専用の操作列で設定を選んだ。各構成を6回、実行順を変えて測定した。
    連続、ビット反転、64語刻みの衝突と分散、4語1版を比較。異なる語数は8〜1,024で、
    1周、2周に加えて合計1,024読取の条件も置いた。配置によってキャッシュの影響も変わり得る。</p>
    <p>論理セルと版の代表に各4,096ビットと256枠の位置ヒントを選んだ。
    試行ごとに表を初期化するため、実読が短い場合は負担が残る。追加2,048 B をログ配列の10%に収め、
    R ≥ 256 かつ 24R + 32W ≥ 20,480 の場合に使う。詳しくは
    <a href="../bench/applications/optimization/selection.md">選定記録</a>を参照。</p>
    <p class="muted">速度比は同じ配置・容量での現行時間÷各構成の時間。空試行は開始・中止だけを10万回繰り返した。
    時間は通常版、走査と適用の確認は計数版。合成負荷は候補の採否に使わない。</p>
    {explorer("controls")}</section>"""


def resources(data):
    memory, sizes, locks = [], [], []
    for r in data["footprint"]:
        memory.append((NAMES[r["variant"]], NAMES[r["engine"]], r["capacity"], r["writes"],
                       f'{r["scratch_bytes"]:,}', fmt(r["scratch_bytes_ratio"], 4),
                       f'{r["touched_bytes"]:,}', fmt(r["touched_bytes_ratio"], 4), f'{r["store_bytes"]:,}'))
    for r in data["code"]:
        sizes.append((NAMES[r["variant"]], r["program"], f'{r["text_bytes"]:,}', fmt(r["text_bytes_ratio"], 5),
                      f'{r["file_bytes"]:,}'))
    for r in data["locks"]:
        locks.append((NAMES[r["variant"]], r["words_per_version"], r["r"], r["w"], r["read_versions"],
                      r["cas_success"], r["releases"], r["validations"], r["hold_median_ns"], r["hold_p99_ns"],
                      r["clock_median_ns"], r["clock_p99_ns"]))
    metrics = {"scratch_bytes": "作業領域", "store_bytes": "ストア", "touched_bytes": "実測スタック",
               "text_bytes": "コード"}
    peaks = [(NAMES[r["comparison"]], *(fmt(r["max_"+name+"_ratio"], 5) for name in metrics),
              NAMES[r["within_resource_target"]]) for r in data["verdict"]]
    return f"""<section id="resources">{title(7, '追加領域とロック保持区間')}
    <p>各項目について同条件の現行に対する最大比を示す。目安は各1.10倍。
    代表的な容量で2,048セルの固定ストアと
    ワーカー別の作業領域を測り、実行コードは各実行ファイルの <code>.text</code> を比較した。</p>
    {table("資源の最大比", ["試作", *metrics.values(), "目安内"], peaks)}
    <details><summary>固定長の領域とスタックの実測値</summary>
    <p>通常版の専用プロセスで、共有ストアの作成後、作業領域の初期化から確定までに実際に触れた
    スタックの深さを調べた。GDB で2種類の値を事前に埋め、観測した深さの大きい方を採用。
    アプリ全体の最大スタックを保証する測定ではない。</p>
    {table("固定長の実測", ["構成", "方式", "R", "W", "領域 B", "比", "深さ B", "比", "ストア B"], memory)}</details>
    <details><summary>実行コードとファイル全体の寸法</summary>
    {table("実行コード", ["構成", "実行ファイル", ".text B", "比", "ファイル B"], sizes)}
    <p>インライン化とリンク配置も含む実行ファイルの比。参照実装、コンパイラ、マクロは実行時依存から除外した。</p></details>
    <details><summary>最初の CAS 成功直後から最後の解放直後まで</summary>
    <p>単一ワーカーの別ビルドで R 語を2周読み、先頭 W 語を更新。1語1版はセル別、4語1版は版共有。
    1回の予熱を除く1,001回。保持区間の値には観測フックと時計の負荷が乗る。時計を連続して2回読んだ値も掲載する。
    この差し引きから通常版の保持時間を推定したり、小さな差を高速化の根拠にしたりしない。</p>
    {table("無競合の計数と時間", ["構成", "語/版", "R", "W", "G", "CAS", "解放", "検証",
     "保持 ns", "p99 ns", "時計 ns", "時計 p99 ns"], locks)}</details>
    <h3>理論上の上限</h3>
    <p>共有セル N 個、セル操作 T 回、読取・書込容量 R・W、初期化する表 B 語なら、
    ログ処理は1試行最悪 O(B + T(R+W+1))。初読で異なる版 G 個の検証に O(G²) が残る。
    未設定ビットだけが不在を示す。位置は有効長と実際の番号を照合し、衝突時は線形探索する。</p>
    <p>共有ストアは O(N)、P 人の作業領域は O(P(R+W+B+1))。版共有で更新先 H 群、更新 w 語なら
    CAS は最大 H 回、取得前の準備は O(w log(w+1) + HG)、固定ストアでのロック保持中は O(H+G+w)。
    STM の1呼出しは初回込み最大8試行。再投入、業務内の複数回の呼出し、再探索は別途発生する。</p>
    </section>"""


def evidence(data):
    meta = one(data["artifacts"], comparison="aa")
    history = ""
    if meta["run"] == PUBLISHED_RUN:
        history = ("初回 A/A 中には制御コアでログ確認や集計コードの編集があった。"
                   "追測・候補比較・補足測定では追加操作を止めた。"
                   "補足は後の時間帯のため、差の原因を追加操作だけに帰することはできない。")
    overlap = ("判定用と補足は13〜24対を共有する。" if one(data["stages"], comparison="aa")["pairs"] == 24
               else "判定用と補足は測定行を共有しない。")
    counters = [(NAMES[r["comparison"]], r["pairs"],
                 *(f'{r[k]:,}' for k in ("short", "stamp", "clock_retries", "stamp_failures")))
                for r in data["stages"]]
    observations = []
    for r in data["environment"]:
        def temp(key):
            return fmt(r[key]/1000, 2) if r[key] is not None else "—"
        observations.append((NAMES[r["comparison"]], NAMES[r["suite"]], r["windows"], r["processes"],
                             temp("tctl_min_mC"), temp("tctl_max_mC"), r["pswpin"], r["pswpout"],
                             *(f'{r[k]:,}' for k in ("worker_device_irqs", "worker_other_irqs", "worker_softirqs"))))
    changed = [r for r in data["sensitivity"] if r["accurate"] != r["original_accurate"]]
    updates = [(condition_name(r), NAMES[r["original_accurate"]], NAMES[r["accurate"]],
                ci(r, "speed"), ci(r, "p99")) for r in changed]
    sensitivity = table("補足測定で精度の判定が変わる条件",
                        ["条件", "判定用 A/A 合格", "補足 A/A 合格", "補足の速度比", "補足の p99 比"], updates) if changed else ""
    accepted = sum(r["accurate"] == "True" for r in data["sensitivity"])
    links = "".join(f'<a href="../bench/applications/optimization/data/{key}.csv">{caption}'
                    f'<span>{key}.csv　{n:,} 行</span></a>' for key, (n, caption) in FILES.items())
    return f"""<section id="evidence">{title(8, '測定の条件と記録')}
    <p>実行 ID <code>{escape(meta["run"])}</code>。HX90、SMT 無効、3.2 GHz 設定、制御は CPU 0、
    測定は CPU 2・4・6・8・10・12・14。計測を重ねず、前後に設定と HPET を照合した。
    {escape(meta['rustc'])}、64ビット版、SeqCst。比較元は
    <code>{escape(meta["revision"])}</code> のアルゴリズム。計測変更を共通にした同じソースからビルドした。</p>
    <p>条件ごとに左右を隣接させ、対ごとに順序を反転した。時計の一時的な不合格があれば対で取り直す規則とし、
    正常に完了した遅い反復を残した。集計で時計、実行ファイル、入力、方式、予定表と件数を再検査した。</p>
    {table("判定用の測定行数と再測定", ["比較", "対数", "短い取引", "STAMP", "短い取引の再測定", "STAMP の失敗記録"], counters)}
    <p class="muted">測定行数は左右の合計。再測定は取り直した組の数。STAMP では要求ごとのデータを保存せず、
    集計、検査結果と時計証跡を保持した。割り込み環境、非同期待機、委譲の性能は対象外。</p>
    <h3>STAMP の補足測定</h3>
    <p>{history}STAMP の初回12対と同じ予定を再実行し、初回分をこの再実行で置き換えた場合の精度も確認した。
    補足の精度合格は {accepted} / 48 条件。判定用から変わる条件は {len(changed)} 件。
    {overlap}補足測定は対数や候補の合否を変更しない。</p>{sensitivity}
    <details><summary>境界温度と計測前後のカウンタの差</summary>
    {table("実験の前後で観測した環境", ["比較", "対象", "区間", "実行", "最低 ℃", "最高 ℃", "入", "出",
           "機器 IRQ", "その他 IRQ", "softirq"], observations)}
    <p>温度は計測前後の Tctl。入・出は全機のスワップページ数。割り込みの列はワーカー用7コアの累計差で、
    数字の IRQ、その他の CPU 別割り込み、ソフト割り込みに分けた。各区間には計測外の準備も含む。
    実行数と時刻の重複検査は、STAMP では採用した行の最初のワーカーの開始から最後の終了まで、
    短い取引では時計検査による取り直しを含む子プロセスの起動から終了までを対象にした。
    瞬間的な最高温度や実効周波数は測っていない。ワーカーでの割り込みや遅延の大きさで反復を除外しない。</p></details>
    <h3>CSV と検査記録</h3>
    <p><a href="../bench/applications/optimization/data/summary.json">集計ファイルの SHA-256 一覧</a>で
    全ての CSV が同じ集計に属することを確認してからこのページを生成した。</p>
    <div class="data-links">{links}</div>
    <p><a href="../plan/local_search_optimization.md">実施計画</a>　·　
    <a href="../bench/applications/optimization/scope.md">判定条件</a>　·　
    <a href="../bench/applications/optimization/verification.md">正しさの検査</a>　·　
    <a href="../bench/applications/optimization/README.md">再現手順</a>　·　
    <a href="../bench/stamp/README.md">STAMP の測定手順</a></p></section>"""


def render(data):
    n = validate(data)
    css = (HERE.parent/"style.css").read_text() + "\n" + (HERE/"style.css").read_text()
    js = (HERE/"view.js").read_text()
    # Never interpret a CSV value as executable markup, including in a file: URL.
    payload = json.dumps(tables.payload(data), separators=(",", ":"), allow_nan=False, ensure_ascii=False)
    payload = payload.replace("<", "\\u003c").replace(">", "\\u003e").replace("&", "\\u0026")
    html = f"""<!doctype html>
<html lang="ja">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>SS-STM の再読とログ探索を STAMP で検証 | EffectSTM</title>
<style>{css}</style>
</head>
<body>{hero(data, n)}
<main id="main">
<noscript><p class="note">主要な結果と検査記録はこのまま読めます。絞り込みには JavaScript を有効にするか、
<a href="#evidence">CSV</a> を参照してください。</p></noscript>
{primary(data)}
{decision(data, n)}
{stamp_results(data)}
{reserve(data)}
{short()}
{controls()}
{resources(data)}
{evidence(data)}
</main>
<footer>EffectSTM　·　HX90　·　SS-STM の再読とログ探索　<a href="#main">先頭へ戻る ↑</a></footer>
<script id="measurements" type="application/json">{payload}</script>
<script>{js}</script>
</body></html>
"""
    return "\n".join(line.rstrip() for line in html.split("\n"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", type=Path, default=HERE/"data")
    parser.add_argument("--out", type=Path, default=Path("docs/local_search_optimization.html"))
    args = parser.parse_args()
    args.out.write_text(render(read(args.data)))


if __name__ == "__main__":
    main()
