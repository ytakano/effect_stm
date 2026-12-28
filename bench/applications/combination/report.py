"""Check the archived short screen and render a self-contained Japanese report."""
import argparse
from collections import defaultdict
import csv
from fractions import Fraction
from hashlib import sha256
from math import isfinite
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent
RESULT = HERE.parents[2]/"docs/reread_combinations.html"
ABC = "compact-ordered-prefetch"
PAIRS = ("compact-ordered", "compact-prefetch", "ordered-prefetch")
CANDIDATES = (ABC, *PAIRS)
LABEL = {"baseline": "既定同士", "position": "P", "compact": "2a", "ordered": "2b",
         "prefetch": "3a", "position-prefetch": "P＋3a", "compact-ordered": "2a＋2b",
         "compact-prefetch": "2a＋3a", "ordered-prefetch": "2b＋3a", ABC: "2a＋2b＋3a"}
MODE = {"abc": LABEL[ABC], "off": "全無効", "ab": "2a＋2b", "ac": "2a＋3a", "bc": "2b＋3a"}
METRICS = ("speed", "p99", "success", "limit")
FIELDS = ("suite", "app", "input", "method", "workers")
APP = {"intruder": "Intruder", "kmeans": "K-means", "labyrinth": "Labyrinth",
       "read8": "read8", "hot-inc": "hot-inc", "private-inc": "private-inc"}
CASES = {"ascending": "昇順", "descending": "降順", "shuffled": "シャッフル", "duplicate": "非連続の重複",
         "break": "初周のみ打切り", "adjacent": "追加直後の再読"}
BASE = "../bench/applications/combination/"
METRIC_LABEL = {"speed": "処理率", "p99": "p99", "success": "成功割合", "limit": "上限到達率"}


def require(ok, msg):
    if not ok:
        raise ValueError(msg)


def read(name, directory=HERE/"data"):
    with (directory/(name+".csv")).open(newline="", encoding="utf-8") as stream:
        return list(csv.DictReader(stream))


def verify_archive(directory=HERE):
    # Both experiments use the same block names, including main-aa. Checking
    # summaries alone cannot detect swapping an entire block and its summary.
    files = {p.relative_to(directory).as_posix(): p for p in (directory/"data").rglob("*.csv")}
    for line in (directory/"data.sha256").read_text(encoding="utf-8").splitlines():
        digest, name = line.split("  ", 1)
        require(name in files, f"missing or repeated archive member {name}")
        require(sha256(files.pop(name).read_bytes()).hexdigest() == digest, f"changed archive member {name}")
    require(not files, "unlisted archive member")


def number(row, key):
    value = float(row[key])
    require(isfinite(value), f"invalid {key}")
    return value


def axes(row):
    return tuple(row[k] for k in FIELDS)


def grouped(rows, keys):
    groups = defaultdict(list)
    for row in rows:
        groups[tuple(row[k] for k in keys)].append(row)
    return groups


def one(rows, **match):
    [result] = [r for r in rows if all(r[k] == v for k, v in match.items())]
    return result


def failures(row, primary=False):
    bad = [number(row, "speed") < (1.05 if primary else .97), number(row, "p99") > 1.05]
    if row["suite"] == "stamp":
        bad.extend((number(row, "success") < -.01, number(row, "limit") > .01))
    return " ".join(k for k, fail in zip(METRICS, bad) if fail)


def check_screen(data, *, filtered=False):
    """Check the published selection against all archived per-pair observations."""
    candidates = (ABC,) if filtered else CANDIDATES
    samples = grouped(data["pairs"], ("block", *FIELDS))
    summaries = {}
    for r in data["medians"]:
        key = (r["block"], *axes(r))
        n = int(r["pairs"])
        values = samples.pop(key, [])
        require(n in (6, 12) and len(values) == n and (n == 12) == r["block"].startswith("check-"),
                "wrong sample size")
        stage, name = r["block"].removeprefix("check-").split("-", 1)
        if stage == "direct":
            require(not filtered and name in PAIRS and r["left"] == name and n == 6, "wrong direct comparison")
            stage, name = "main", ABC
        else:
            require(stage in ("main", "guard") and r["left"] == "baseline", "wrong control")
        require(r["right"] == ("baseline" if name == "aa" else name) and
                r.get("comparison", name) == name and r.get("stage", stage) == stage, "wrong series")
        for i, v in enumerate(values, 1):
            require(int(v["pair"]) == i and v["first"] == ("left" if i%2 else "right")
                    and v["comparison"] == name and v["stage"] == stage
                    and all(v[k] == r[k] for k in ("left", "right")),
                    "wrong sample order or comparison")
        for metric in METRICS:
            seq = sorted(number(v, metric) for v in values)
            require(seq[0] > 0 if metric in METRICS[:2] else max(map(abs, seq)) <= 1, "invalid observations")
            for suffix, expected in zip(("", "_min", "_max", "_lo", "_hi"),
                                        (median(seq), seq[0], seq[-1], seq[2], seq[-3]), strict=True):
                if n == 6 and suffix in ("_lo", "_hi"):
                    require(r[metric+suffix] == "", "rank interval on six pairs")
                else:
                    require(number(r, metric+suffix) == expected, "incorrect published summary")
        summaries[key] = r
    require(not samples and len(summaries) == (34 if filtered else 86), "incomplete screen")
    scope = {axes(r) for r in data["medians"] if r["block"] in ("main-aa", "guard-aa")}
    expected = {(c, *k) for c in candidates for k in scope}
    require(len(scope) == 12, "wrong control scope")
    rechecks = set()
    for row in data["decisions"]:
        name, stage = ABC if filtered else row["candidate"], row["stage"]
        require((name, *axes(row)) in expected, "duplicate or unexpected decision")
        expected.remove((name, *axes(row)))
        block = stage+"-"+name
        key = ("check-"+block, *axes(row))
        checked = key in summaries
        initial = summaries[block, *axes(row)]
        trigger = failures(initial, stage == "main") or failures(summaries[stage+"-aa", *axes(row)])
        require(checked == bool(trigger), "incorrect recheck selection")
        if checked:
            rechecks.update((key, ("check-"+stage+"-aa", *axes(row))))
        final = summaries[key] if checked else initial
        aa = summaries[("check-" if checked else "")+stage+"-aa", *axes(row)]
        require(initial["left"] == "baseline" and initial["right"] == name and
                aa["left"] == aa["right"] == "baseline" and final["right"] == name
                and final["left"] == "baseline" and row["pairs"] == final["pairs"]
                and all(number(row, k) == number(final, k) for k in METRICS), "wrong decision sample")
        if filtered:
            require(all(row[k] == final[k] for k in final if k not in ("block", "left", "right")),
                    "wrong filtered decision detail")
        flags = failures(final, stage == "main")
        outcome = "hold" if failures(aa) else "stop" if flags else "advance"
        require(row["screen"] == outcome and row["issues"] == flags and row["aa"] == failures(aa)
                and row["initially"] == failures(initial, stage == "main"), "wrong screening decision")
    require(not expected, "missing decision")
    require(rechecks == {k for k in summaries if k[0].startswith("check-")}, "wrong recheck union")


def check_extras(data):
    for name, keys, count, length in (("within/pairs", ("left_mode", *FIELDS), 16, 6),
                                      ("tail", ("comparison", "case"), 18, 12)):
        groups = grouped(data[name], keys)
        require(len(groups) == count, "missing diagnostic conditions")
        for group in groups.values():
            require(len(group) == length, "incomplete diagnostic pair series")
            for i, row in enumerate(group, 1):
                require(int(row["pair"]) == i and row["first"] == ("left" if i%2 else "right"),
                        "wrong diagnostic order")
                if name == "tail":
                    left, right = number(row, "left_ns"), number(row, "right_ns")
                    require(abs(left/right - number(row, "speed")) < 1e-12, "incorrect cursor speed")
                else:
                    success = {}
                    for side in ("left", "right"):
                        n, completed = int(row[side+"_units"]), int(row[side+"_success"])
                        require(n > 0 and 0 <= completed <= n, "invalid completion counts")
                        success[side] = Fraction(completed, n)
                    require(row["right_mode"] == "abc" and row["left_mode"] in MODE
                            and row["p99_first"] == ("right" if i%2 else "left")
                            and number(row, "success") == float(success["right"] - success["left"])
                            and number(row, "right_rate")/number(row, "left_rate") == number(row, "speed")
                            and number(row, "right_p99_ns")/number(row, "left_p99_ns") == number(row, "p99"),
                            "incorrect switch comparison")


def table(caption, fields, body, matrix=False):
    attr = ' id="matrix"' if matrix else ''
    head = "".join(f'<th scope="col">{field}</th>' for field in fields)
    lines = []
    for row in body:
        attrs, cells = row if matrix else ("", row)
        require(len(cells) == len(fields), "wrong display columns")
        lines.append(f'<tr{attrs}><th scope="row">{cells[0]}</th>'+
                     "".join(f"<td>{item}</td>" for item in cells[1:])+"</tr>")
    return (f'<div class="scroll" tabindex="0"{attr}><table class="sticky"><caption>{caption}</caption>'
            f'<thead><tr>{head}</tr></thead><tbody>'+"\n".join(lines)+"</tbody></table></div>")


def val(r, metric, digits=3):
    x = number(r, metric)
    if metric.split("_")[0] in ("success", "limit") and metric != "success_speed":
        return f"{100*x:+.{digits}f}"
    return f"{x:.{digits}f}"


def plot(data, field, title, ticks):
    def pos(x):
        pct = 100*(x-ticks[0])/(ticks[-1]-ticks[0])
        require(0 <= pct <= 100, "chart limits exceeded")
        return pct

    axis = "".join(f'<span style="left:{pos(x)}%">{x:.2f}</span>' for x in ticks)
    content = ""
    for name in CANDIDATES:
        r = one(data["medians"], block="main-"+name)
        low, mid, high = (pos(number(r, field+k)) for k in ("_min", "", "_max"))
        content += f"""<div class="plot"><div class="flexline"><span>{LABEL[name]}</span>
<span class="interval">{val(r,field)} <small>（{val(r,field+'_min')}〜{val(r,field+'_max')}）</small></span>
</div><div class="bar" aria-hidden="true"><i style="left:{low:.3f}%;width:{high-low:.3f}%"></i>
<b style="left:{mid:.3f}%"></b></div></div>"""
    return f'<figure class="box"><h3>{title}</h3><div class="axis" aria-hidden="true">{axis}</div>{content}</figure>'


def condition(r):
    suffix = (" "+r["input"]) if r["input"] else ""
    return APP[r["app"]]+suffix


def matrix(data):
    controls = [("candidate", "組合せ", [(k, LABEL[k]) for k in CANDIDATES]),
                ("app", "負荷", APP.items()), ("status", "選別", [("stop", "見送り条件"), ("advance", "範囲内")])]
    filters = ""
    for name, title, choices in controls:
        options = "".join(f'<option value="{k}">{label}</option>' for k, label in choices)
        filters += f'<label>{title}<select name="{name}"><option value="">すべて</option>{options}</select></label>'
    body = []
    for candidate in CANDIDATES:
        for row in data["decisions"]:
            if row["candidate"] != candidate:
                continue
            status = row["screen"]
            bad = row["issues"].split()
            require(status in ("advance", "stop"), "unexpected unresolved condition")
            note = "・".join(METRIC_LABEL[k] for k in bad)
            verdict = f'<span class="badge reject">{note}</span>' if bad else "範囲内"
            attrs = f' data-candidate="{candidate}" data-app="{row["app"]}" data-status="{status}"'
            group = "セル別" if row["method"] == "ss" else "版共有"
            fields = []
            block = ("check-" if row["pairs"] == "12" else "")+row["stage"]+"-"+candidate
            summary = one(data["medians"], block=block, **dict(zip(FIELDS, axes(row), strict=True)))
            for k in METRICS:
                if row["suite"] == "short" and k in ("success", "limit"):
                    fields.append("—")
                    continue
                css = "metric badnum" if k in bad else "metric"
                detail = ""
                if row["pairs"] == "12":
                    detail = f'<small>{val(summary,k+"_lo")}〜{val(summary,k+"_hi")}</small>'
                fields.append(f'<span class="{css}">{val(row,k)}{detail}</span>')
            body.append((attrs, [LABEL[candidate], condition(row), group, row["workers"], row["pairs"],
                                 *fields, verdict]))
    grid = table("選別に使った48件。12対の下段は小さい順に3〜10番の範囲",
                 ("組合せ", "負荷・入力", "方式", "ワーカー", "対", "処理率比", "p99 比", "成功差 pt",
                  "上限差 pt", "外れた目安"), body, True)
    return (f'<div class="box" id="controls" hidden><form id="filters">{filters}'
            '<button type="reset">絞り込みを解除</button></form>'
            '<output id="count" aria-live="polite"></output></div>'+grid)

def main_tables(data):
    screen, details = data["medians"], data["stamp"]
    plots = ('<div class="grid">'+plot(data, "speed", "処理率比　大きいほど速い", [1, 1.10, 1.20, 1.30])+
             plot(data, "p99", "全取引 p99 比　小さいほど短い", [0, .25, .5, .75, 1])+"</div>")
    headline = []
    for name in (*CANDIDATES, "aa"):
        m = one(screen, block="main-"+name)
        app = [one(screen, block="check-guard-"+name, app=app, method="ss") for app in ("intruder", "labyrinth")]
        n = sum(r["screen"] == "stop" and r["candidate"] == name for r in data["decisions"])
        headline.append([LABEL[m["right"]], val(m, "speed"), val(m, "p99"), val(app[0], "speed"),
                         val(app[1], "success", 2), f"{n} / 12" if name != "aa" else "—"])
    key_table = table("主条件は6対、共通する見送り条件は別の12対で再確認",
                      ("構成", "主条件の処理率比", "主条件の p99 比", "Intruder の処理率比",
                       "入力0の経路確保率差 pt", "目安を外れた数"), headline)
    direct = []
    for name in PAIRS:
        block = "direct-"+name
        m = one(screen, block=block)
        a = one(details, block=block)
        direct.append([LABEL[name], *[val(m, k) for k in ("speed", "p99", "success")],
                       f'{number(a,"left_reroutes_per_unit"):.3f} → {number(a,"right_reroutes_per_unit"):.3f}',
                       f'{number(a,"left_calls_per_unit"):.1f} → {number(a,"right_calls_per_unit"):.1f}'])
    direct = table("3案併用 ÷ 各2案。Labyrinth 入力1・セル別・7ワーカーで直接測った各6対",
                   ("比較元", "処理率比", "p99 比", "確保率差 pt", "再探索数 / 依頼", "取引呼出数 / 依頼"), direct)
    controls = []
    for name in ("aa", "position", "compact", "ordered", "prefetch", "position-prefetch", *PAIRS, ABC):
        row = one(screen, block="main-"+name)
        controls.append([LABEL[row["right"]], *[val(row, k) for k in METRICS]])
    all_main = table("各構成 ÷ 同じソースから作った既定版。構成ごとに新しい対を測定",
                     ("構成", "処理率比", "p99 比", "確保率差 pt", "上限到達率差 pt"), controls)
    return plots, key_table, direct, all_main


def quality(data):
    res = []
    for block, idx in (("main-", "1"), ("check-guard-", "0")):
        row = one(data["stamp"], block=block+ABC, app="labyrinth", method="ss")
        source = one(data["medians"], block=block+ABC, app="labyrinth", method="ss")
        for side, label in (("left", "既定"), ("right", "3案併用")):
            def item(key):
                return number(row, side+"_"+key)
            res.append([f'入力{idx}　{label}', f'{item("rate"):,.0f}', f'{item("success_per_s"):,.0f}',
                        f'{100*item("success_fraction"):.2f}%', f'{item("p99_ns"):,.0f}',
                        val(row, "success_speed") if side == "right" else "—",
                        val(source, "success", 2) if side == "right" else "—"])
    return table("セル別 Labyrinth の3案併用。入力1は7ワーカー、入力0は3ワーカー",
                 ("入力・構成", "全依頼 / 秒", "確保 / 秒", "確保率", "p99 ns", "確保 / 秒の比", "確保率差 pt"), res)


def by_order(data):
    rows = []
    for name in (*CANDIDATES, "aa"):
        cols = [LABEL[name if name != "aa" else "baseline"]]
        for app, metric, floor in (("intruder", "speed", .97), ("labyrinth", "success", -.01)):
            selected = [r for r in data["pairs"] if r["block"] == "check-guard-"+name
                        and r["app"] == app and r["method"] == "ss"]
            for side in ("left", "right"):
                values = [number(r, metric) for r in selected if r["first"] == side]
                require(len(values) == 6, "unequal order counts")
                cols.append(val({metric: median(values)}, metric))
            cols.append(f'{sum(number(r,metric) < floor for r in selected)} / 12')
        rows.append(cols)
    return table("再確認の処理率比と確保率差を実行順に分けた中央値。目安未満は各対を数えたもの",
                 ("構成", "Intruder 左先", "右先", "0.97未満", "入力0 左先 pt", "右先 pt", "−1 pt 未満"), rows)


def synthetic(data):
    rows = []
    for case, label in list(CASES.items())[:5]:
        cases = [one(data["updates"], left=left, right=ABC, case=case) for left in ("baseline", *PAIRS)]
        b = cases[0]
        def shift(k):
            return f'{int(b["left_"+k]):,} → {int(b["right_"+k]):,}'
        rows.append([label, *[val(c, "speed") for c in cases], shift("revalidate"), shift("pending"), shift("link")])
    updates = table("間接更新64回。3案併用と各比較元の速度比、既定から3案併用への走査項目数の変化",
                    ("更新順序", "対既定", *[f"対{LABEL[k]}" for k in PAIRS], "再検証", "仮書込み", "既読との対応"), rows)
    rows = []
    for pattern, label in (("single", "1周"), ("twice", "2周"), ("gather", "間接参照"),
                           ("duplicate", "重複あり"), ("early", "初回で打切り")):
        rows.append([label, *(val(one(data["loops"], variant=ABC, words=str(n), pattern=pattern), "speed")
                              for n in (8, 64, 256, 1024))])
    loops = table("読取専用。3案併用と既定版の速度比", ("パターン", "8語", "64語", "256語", "1,024語"), rows)
    rows = []
    for case, label in CASES.items():
        values = grouped([r for r in data["tail"] if r["case"] == case], ("comparison",))
        sets = [values[k,] for k in ("aa", "advance", "filter")]
        rows.append([label, *(f'{median(number(r,"speed") for r in g):.3f}' for g in sets),
                     *(f'{int(g[0]["right_slot"]):,}' for g in sets)])
    tail = table("初周の打切り後に予測が外れる場合の追加診断。元の3案併用との速度比と読取ログの探索項目数",
                 ("条件", "元版同士", "末尾を進める", "ビットで除外", "元版の項目", "末尾の項目", "除外の項目"), rows)
    return updates, loops, tail


def switch_table(data):
    rows = []
    for key, group in grouped(data["within/pairs"], ("left_mode", *FIELDS)).items():
        mode, _, _, _, method, workers = key
        label = MODE[mode] if mode != "abc" else "3案併用同士"
        rows.append([label, condition(group[0]), "セル別" if method == "ss" else "版共有", workers,
                     *(f'{median(number(r,k) for r in group):.3f}' for k in METRICS[:2]),
                     f'{100*median(number(r,"success") for r in group):+.3f}'])
    return table("同じ診断バイナリの3案併用 ÷ 左のモード。1実行150 ms、各6対",
                 ("比較元", "負荷・入力", "方式", "ワーカー", "処理率比", "p99 比", "成功差 pt"), rows)


def filter_table(data):
    rows = []
    for row in data["decisions"]:
        if row["stage"] != "main" and row["pairs"] == "6":
            continue
        bad = row["issues"].split()
        require(row["screen"] == ("stop" if bad else "advance"), "unexpected filtered hold")
        problem = "・".join(METRIC_LABEL[k] for k in bad)
        rows.append([condition(row), "セル別" if row["method"] == "ss" else "版共有", row["workers"],
                     row["pairs"], val(row, "speed"), val(row, "p99"),
                     val(row, "success", 2) if row["suite"] == "stamp" else "—",
                     f'<span class="badge reject">{problem}</span>' if problem else "範囲内"])
    return table("既読ビットで除外した3案併用 ÷ 新しい既定版。主条件と再確認した5条件",
                 ("負荷・入力", "方式", "ワーカー", "対", "処理率比", "p99 比", "成功差 pt", "外れた目安"), rows)


def resources():
    fixed = read("resources/footprint")
    generated = read("resources/generated")
    code = read("resources/code")
    rows = []
    for label, source, match, key in (
        ("共有ストア", fixed, dict(capacity="648", engine="ss-stm-64"), "store_bytes"),
        ("ワーカーごとの作業領域", fixed, dict(capacity="648", engine="ss-stm-64"), "scratch_bytes"),
        ("試行状態", fixed, dict(capacity="648", engine="ss-stm-64"), "tx_bytes"),
        ("固定プローブのスタック", fixed, dict(capacity="648", engine="ss-stm-64"), "touched_bytes"),
        ("1,024語の間接読取のスタック", generated, dict(pattern="gather"), "touched_bytes"),
        ("実行ファイルの .text", code, dict(program="stm-bench"), "text_bytes"),
    ):
        left, right = (int(one(source, variant=name, **match)[key]) for name in ("baseline", ABC))
        rows.append([label, f"{left:,}", f"{right:,}", f"{right-left:+,}"])
    return table("セル別の SS-STM で測ったバイト数。固定プローブは読取容量648、書込容量216",
                 ("対象", "既定", "3案併用", "増減"), rows)


def render():
    verify_archive()
    files = ("medians", "stamp", "pairs", "decisions", "loops", "updates", "tail", "within/pairs")
    data = {file: read(file) for file in files}
    followup = {name: read("filtered/"+name) for name in ("medians", "pairs", "decisions")}
    check_screen(data)
    check_screen(followup, filtered=True)
    require({axes(r) for r in data["decisions"]} == {axes(r) for r in followup["decisions"]},
            "different follow-up conditions")
    check_extras(data)
    plots, key_table, direct, controls = main_tables(data)
    updates, loops, tail = synthetic(data)
    style = (HERE.parent/"reread/report.css").read_text(encoding="utf-8")
    return f"""<!doctype html>
<html lang="ja"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>SS-STM の再読最適化を組み合わせる | EffectSTM</title>
<style>{style}
h1 span {{ display: inline-block }}
header p {{ text-wrap: balance }}
.key {{ display: flex; gap: 1rem 4.5rem; margin: 1.4rem 0 0; flex-wrap: wrap }}
.key dt {{ color: #d2ebe4; font-size: .88rem }}
.key dd {{ font: bold 2.1rem/1.3 var(--mono); color: #94f1d5; margin: .2rem 0 0 }}
.key dd span {{ font: 500 1rem sans-serif; margin-left: .3em }}
.axis span {{ white-space: nowrap }}
.note a {{ overflow-wrap: anywhere }}
@media (max-width: 620px) {{
  header p {{ text-wrap: pretty }}
  .key {{ justify-content: space-between; column-gap: .4rem }}
  .key dt {{ font-size: .76rem }}
  .key dd {{ font-size: 1.45rem }}
  .key dd span {{ font-size: .8rem }}
}}
</style></head>
<body><a class="skip" href="#results">本文へ</a>
<header><div class="wrap">
<div class="mast"><span class="brand">EffectSTM　/　SS-STM</span><span>2026年12月28日　開発用の短時間評価</span>
<a href="reread_optimization.html">前回の単独評価へ</a></div>
<h1><span>SS-STM の再読最適化を</span><span>組み合わせる</span></h1>
<p>3案を併用すると Labyrinth の主条件で処理率と p99 が改善した。
4通りの組合せすべてで Intruder の処理率と別の迷路での経路確保率が下がったため、併用を見送った。</p>
<dl class="key"><div><dt>3案併用の処理率</dt><dd>+14.7<span>%</span></dd></div>
<div><dt>3案併用の p99</dt><dd>−79.2<span>%</span></dd></div>
<div><dt>全条件へ進んだ案</dt><dd>0<span>／ 4 通り</span></dd></div></dl></div></header>
<nav aria-label="このページの内容"><div class="wrap"><a href="#results">4通りの比較</a>
<a href="#quality">経路確保率</a><a href="#synthetic">合成負荷</a><a href="#filter">既読ビット</a><a href="#within">同一バイナリ</a>
<a href="#all">条件別の判定</a><a href="#method">測定方法</a></div></nav>
<main>
<section id="results"><h2><span class="num">01</span>主条件の処理率と p99</h2>
<p class="note">この報告の「既定」は実験時の基準版を指す。実験後に
<a href="../plan/reread_optimization.md#採用した2b">2b 単独を採用</a>した。
STM 呼出の p99 は取引本体、検証、確定や呼出内の再試行を含む。
呼出外の経路探索や、試行上限後にアプリが再投入するまでの時間は含めない。</p>
<p>併用4通りで処理率比の中央値が最大だったのは2a＋2b、p99 比が最小だったのは2b＋3a。
どちらも2位と測定範囲が重なる。主条件は Labyrinth 入力1、セルごとに版を持つ SS-STM、7ワーカー。
処理率には経路を確保できなかった依頼も含む。p99 は全 STM 呼出の所要時間の99パーセンタイルを表す。
STAMP ではヒストグラムから推定する。</p>
<ul><li><strong>2a　重複後の位置補正</strong>　再登場したセルの直後で予測位置を補正し、既読版を再利用する。</li>
<li><strong>2b　書込み探索の短縮</strong>　直前の読取位置で書込先を照合し、仮書込みがないと分かる探索も省く。</li>
<li><strong>3a　途中終了に対応した先読み</strong>　途中終了し得るループでは第2反復から版をまとめて採取する。</li></ul>
<p class="note">2a と2b は同じ読取列を持つ二つのループで既読位置を確認する処理 P を共有する。
負荷名やワーカー数による切替はない。<a href="../plan/reread_optimization.md">設計と計算量</a></p>
{plots}
<p class="note">点は既定版に対する6対の比の中央値。線と括弧は最小〜最大。横軸の範囲は指標ごとに異なる。</p>
{key_table}
<p class="note">Intruder は入力1・セル別・5ワーカー。入力0は Labyrinth・セル別・3ワーカー。
目安を外れた数は主条件1件と回帰確認11件の合計に対する件数。</p>
<h3>各2案から3案へ、何が変わるか</h3>
<p>2a＋2b に3aを加えると、p99 は約半分になる一方で、処理率は5.9%下がった。
依頼あたりの再探索と取引呼出も増えている。個々の長い取引の短縮だけから、依頼全体の処理率は予測できない。</p>
{direct}
<p class="note">右の2列は各側の中央値。予約に使う格子語は昇順に重複排除されており、
2b＋3a に2aを加える比較では、重複補正が効く状況はほとんどない。</p>
<details><summary>P、単独構成、既定同士を含む主条件の比較</summary>{controls}
<p class="note">旧試作と異なり、今回は2b単独でも実際の読取位置を渡す。主条件だけで測った対照構成には合否を付けていない。</p></details>
</section>
<section id="quality"><h2><span class="num">02</span>毎秒の経路確保数と、依頼ごとの確保率</h2>
<p>入力0では毎秒の確保件数が14.0%増えたが、確保できた依頼の割合は1.24ポイント低下した。
同じ時間に完了した依頼の中で、経路を確保できなかった割合が増えている。</p>
{quality(data)}
<p class="note">各側の絶対値はそれぞれの中央値。比と差はそれぞれの対で求めてから中央値を取るため、表示した絶対値からの計算とは一致しないことがある。</p>
<div class="callout">ここでの成功は「経路を確保した依頼」。STM のコミット成功率とは区別する。
先に確保した経路は後の探索を制約する。並列では完了順序によって結果が変わり得る。
診断用の1ワーカー・1周では全5モードが入力0で96件中60件、入力1で64件中64件を確保した。</div>
<p class="note">入力0の3案併用は、12対中の昇順3〜10番で確保率差が−1.52〜−0.87ポイント。
目安の−1ポイントをまたぐ。Intruder の処理率比は同じ範囲が0.950〜0.954倍で、目安の0.97倍を下回った。</p>
<details><summary>測定の先後で結果が変わるか</summary>{by_order(data)}
<p class="note">左は既定版、右は各候補。既定同士では両方に同じ実行ファイルを使った。
Intruder では各組合せとも左右どちらを先に測っても中央値が0.97倍を下回った。
入力0の3案併用は左先で−0.96ポイント、右先で−1.28ポイントと境界をまたいだ。
各順序は6対ずつで、この内訳は追加の診断に限る。</p></details>
</section>
<section id="synthetic"><h2><span class="num">03</span>重複、書込順序、途中終了を分けて調べる</h2>
<p>1ワーカーで、キーとその参照先を2周読み、2周目に更新する。
非連続の重複を含むとき、2b＋3a に2aを足すと、位置の命中は5回から96回、
再検証は8,823項目から87項目になった。速度比は3.376倍だった。</p>
{updates}
<p class="note">各6対。初周のみ打切りでも2周目の更新は64回行う。
降順では2bの省略が効かない参照先が残る。昇順と降順は共に64回の CAS、非連続の重複では32回。
診断は計時とは別の1要求で行った。</p>
<details><summary>読取専用の5パターンと4サイズ</summary>{loops}
<p class="note">打切り条件では最初の反復で終了する。1,024語を指定しても全ては読まない。
3a はこの条件で版を先取りしないが、境界の判定などは残る。</p></details>
<h3>初周が短いと、次の予測位置をどう動かすべきか</h3>
<p>元の2aでは新規追加だけが続くと、同じ既読位置を繰り返し照合する。
ログの末尾で新規追加に合わせて位置を進めると、打切り後に125項目を省けた。
ところが追加直後に同じセルを再読すると、元の位置命中が失われ、2,080項目多く調べた。
既読ビットが0のときだけ照合を省く方法では、打切り後に62項目を省き、直後の再読も維持できた。</p>
{tail}
<p class="callout">末尾を進めた版は打切り後の更新で1.058倍、追加直後の再読で0.675倍。
ビットで除外した版はそれぞれ1.032倍、1.201倍だった。走査項目数が同じ負荷でも速度差があるため、
削減した項目数だけに原因を絞ることはできない。</p>
<p class="note">各12対。追加直後の再読は、65セルを1個ずつ2回読む反例。上記5条件とは別の読取専用処理。
既読記録は64ビットで、全ビットが立つと照合を省けない。
<a href="{BASE}tail.md">追加診断の条件</a></p>
<h3 id="filter">既読ビットで除外する案を同じ基準で選別する</h3>
<p>合成6条件すべてで元の3案併用を上回ったため、既定版とこの候補を新たにビルドして測った。
主条件で処理率は15.5%上がり、p99 は81.0%下がった。
再確認でも Intruder の処理率と入力0の経路確保率が目安を外れた。
版共有の Labyrinth でも処理率が下がり、p99 が14.3%と25.7%上がった。<strong>この変更も見送った。</strong></p>
{filter_table(followup)}
<p class="note">初回は既定同士と既定対候補で各12条件、計144対。再確認は各5条件、計120対。
private-inc は初回0.9699倍で、再確認では目安を満たした。元の3案併用と直接比べたのは合成6条件だけである。
<a href="{BASE}filtered.md">追加選別の手順</a> · <a href="{BASE}data/filtered/decisions.csv">全12条件</a></p>
</section>
<section id="within"><h2><span class="num">04</span>ビルドを変えずに機能だけ切り替える</h2>
<p>Intruder は位置照合とループ先読みの生成箇所がなく、書込容量も7である。
それでも別ビルドでは、処理を振り分ける関数の大きさが既定の9,040バイトから各併用版の694バイトに変わった。
機能そのものの影響を調べるため、一つの実行ファイルを使ってプロセスごとにモードを変えた。</p>
<p><strong>全無効から3案併用に切り替えると、主条件では処理率1.160倍、p99 は0.207倍。
Intruder は処理率0.9997倍で、別ビルドの低下を再現しなかった。</strong>
入力0では経路確保率が0.925ポイント下がった。初回の選別には別ビルドの結果をそのまま使った。</p>
<p>同じ2a＋2bに3aを加えても、セル別 Labyrinth の処理率比は入力1・7ワーカーで0.925、
入力0・3ワーカーで1.033と方向が変わった。両条件とも p99 は約半分になった。
この2条件は入力とワーカー数が同時に違うため、どちらの影響かは分からない。</p>
{switch_table(data)}
<p class="note">全無効でも各試行の設定読取や生成済みの境界判定は残る。
Intruder と版共有 Labyrinth は最適化の該当箇所がない対照。ただし2bを含む別ビルドでは、
書込容量が16未満でもセル別の試行状態に最大番号用のフィールドが加わる。
K-means は書込容量18で2bの一部が働き得る。
配置やインライン化の影響をこの実験で個別に定量化することはできない。</p>
</section>
<section id="all"><h2><span class="num">05</span>どの条件で選別の目安を外れたか</h2>
<p>初回に目安を外れた13件のうち、再確認でも12件が残った。いずれの組合せも全条件への採否は変わらなかった。
初回に既定同士と候補の両方で範囲内だった条件は再確認していないため、見逃し率は分からない。</p>
<p>各行には選別に使った測定を表示する。12対の行は再確認のみで、最初の6対は
<a href="{BASE}data/medians.csv">全比較の集計表</a>に別に残した。
処理率と p99 は候補÷既定。成功割合と試行上限到達率は候補から既定を引いた差で、
単位はパーセントポイント（pt）。短い取引は処理率と p99 だけで選別した。</p>
{matrix(data)}
<p class="note">短い取引は1セル1群。表示の丸め前に判定した。3案併用の private-inc・7ワーカーは
初回0.911倍から再確認0.979倍に戻り、既定同士の再確認は0.973倍だった。</p>
</section>
<section id="method"><h2><span class="num">06</span>測定方法と再現用の記録</h2>
<ol class="rules"><li>Ryzen 9 5900HX の HX90 で測定。制御は CPU 0、実行は CPU 2〜14 の偶数番号。
共有操作は SeqCst、版は64ビット、1要求の上限は初回を含め8試行。STAMP の基準時計は HPET。</li>
<li>初回は左右の順を交替して各6対。STAMP は1実行150 ms、短い取引はワーカーあたり20万要求。
処理率と全取引の p99 は別に測る。STAMP の p99 は全件を数え、該当する階級の上端と実測最大値の小さい方を使う。
短い取引では全件から順位にあたる値を選ぶ。</li>
<li>処理率比は主条件で1.05以上、他で0.97以上、p99 比は1.05以下を目安とした。
STAMP は成功割合が−1ポイント以上、上限到達率が＋1ポイント以下という目安も設けた。</li>
<li>既定同士または既定対候補で目安を外れた条件を両比較とも新たな12対で再確認し、STAMP は各2秒に延ばした。
既定同士の再確認が目安を外れた場合は保留する。各2案と3案の直接比較は寄与を調べるための6対で終えた。
初回と再確認は合算せず、中央値で選別した。3〜10番の範囲はばらつきの参考であり、
複数条件や繰り返しの選別について補正していない。</li></ol>
<p>全60条件での正式評価は行っていない。同じ実行ファイルによる診断と初周打切りの追加実験は、
選別を終えた後に行った。無線と配送は今回の測定対象から外した。</p>
<details><summary>メモリ使用量と実行ファイルの大きさ</summary>{resources()}
<p class="note">スタックは GDB で観測した高水位。プローブ自身の処理を含み、最悪値の保証には使えない。
10構成、4種類のログ容量、2方式の対応する条件で、ストアと作業領域の大きさは変わらなかった。
<a href="{BASE}data/resources/footprint.csv">全構成の測定値</a></p></details>
<div class="files"><a href="{BASE}README.md">実装と再現手順</a><a href="{BASE}protocol.md">選別の基準</a>
<a href="{BASE}verification.md">検証記録</a>
<a href="{BASE}data/pairs.csv">最初の比較624対</a><a href="{BASE}data/decisions.csv">条件別の判定</a>
<a href="{BASE}data/stamp.csv">STAMP の絶対値</a><a href="{BASE}data/updates.csv">間接更新</a>
<a href="{BASE}data/within/pairs.csv">切替の96対</a><a href="{BASE}data/tail.csv">末尾の追加実験</a>
<a href="{BASE}data/filtered/pairs.csv">既読ビットの264対</a><a href="{BASE}data.sha256">集計表の SHA-256</a></div>
</section>
</main>
<footer><div class="wrap footline"><span class="run">EffectSTM / ss-combination-01</span>
<a href="#results">4通りの比較に戻る</a></div></footer>
<script>
(() => {{
  "use strict";
  const form = document.getElementById("filters");
  const rows = Array.from(document.querySelectorAll("#matrix tbody tr"));
  const count = document.getElementById("count");
  function apply() {{
    const fields = Array.from(form.querySelectorAll("select"));
    let n = 0;
    for (const row of rows) {{
      row.hidden = fields.some(f => f.value && row.dataset[f.name] !== f.value);
      if (!row.hidden) n++;
    }}
    count.textContent = n ? n + " 件を表示 ／ 全 " + rows.length + " 件" : "該当する条件はありません";
  }}
  form.addEventListener("change", apply);
  form.addEventListener("reset", () => queueMicrotask(apply));
  document.getElementById("controls").hidden = false;
  apply();
}})();
</script></body></html>
"""


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    output = render()
    if args.check:
        require(RESULT.read_text(encoding="utf-8") == output, "report differs from archived tables")
    else:
        RESULT.write_text(output, encoding="utf-8")
