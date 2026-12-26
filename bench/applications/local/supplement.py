"""Paired comparisons across the four predeclared routing horizons."""
import csv
from collections import Counter
from io import StringIO
from math import ceil
from urllib.parse import quote

from ..overview import table
from ..records import file_hash, require
from . import reuse
from .report import summarize
from .results import at, fmt, metric, paired

WINDOWS = {"tight": 12, "loose": 96}
WIDTHS = (8, 16, 32, 64, 128)
LINES = [("kernel_seq_x", "更新", "#0b6e6a"), ("seq_x", "処理", "#195bb2"),
         ("wall_seq_x", "全体", "#ae4d0a")]


def collect(prefix, env, build, stages, inventory, series):
    for stage in reuse.SEEDS:
        path = reuse.location(prefix, stage)
        plan, rows = reuse.read(path)
        meta = plan["metadata"]
        require((meta["environment"], meta["binding"]) == (env, build), "different routing experiment")
        status = Counter(r["status"] for r in rows)
        stages.append(["配送追試・"+("予備" if stage == "pilot" else "本番"), "—",
                       f'{status["ok"]:,} / {status.total():,}', status["retry_limit"], status["capacity"],
                       status["timeout"], status["clock_error"]])
        inventory["routing-reuse-"+stage] = dict(manifest=plan["checksum"],
                                               final=file_hash(path/"checks/final.json"))
        if stage == "full":
            points, summary = summarize(rows, stage)
    return section(points, summary, series)


def download(points):
    """A compact projection of all trials, available without a local results directory."""
    fields = ("case", "size", "choices", "shape", "width", "rounds", "method", "workers", "seed", "initial_seed", "status",
              "requests", "changes", "initial_cost", "final_cost", "adopt_pct", "improvement_pct",
              "init_ms", "generation_ms", "kernel_ms", "setup_ms", "process_ms", "post_ms", "wall_ms",
              "rss_mib", "kernel_seq_x", "seq_x", "wall_seq_x", "speedup")
    buffer = StringIO(newline="")
    writer = csv.DictWriter(buffer, fieldnames=fields, restval="NA", extrasaction="ignore")
    writer.writeheader()
    writer.writerows(points)
    data = quote(buffer.getvalue(), safe=",.~-")
    return (f'<a download="routing-reuse.csv" href="data:text/csv;charset=utf-8,{data}">'
            f'追試本番の全 {len(points):,} 点を CSV で保存</a>')


def graph(data, shape, top):
    window = WINDOWS[shape]
    title = f"時間窓 {window}・64 件 / 台"
    def y(ratio):
        return 230 - 184 * ratio/top
    def x(i):
        return 60+115*i
    step = max(0.5, ceil(top * 2/5)/2)
    ticks = sorted({k*step for k in range(int(top/step)+1)} | {1})
    pieces = [f'<div><h4>{title}</h4><svg viewBox="0 0 450 282" role="img" '
              f'aria-label="{title}の直接更新 7 ワーカー。各点の値は下表に記載。">']
    for v in ticks:
        style = 'stroke="#405966" stroke-dasharray="6 4"' if v == 1 else 'stroke="#d5e2e6"'
        pieces.append(f'<path d="M46 {y(v)}H430" {style}/>'
                      f'<text x="40" y="{y(v)+5}" text-anchor="end">{v:g}×</text>')
    for i, rounds in enumerate(reuse.ROUNDS):
        pieces.append(f'<text x="{x(i)}" y="253" text-anchor="middle">{rounds:,}</text>')
    pieces.append('<text x="225" y="277" text-anchor="middle">ラウンド数</text>')
    for i, (field, label, color) in enumerate(LINES):
        pieces.append(f'<path d="M{50+i*132} 16h21" stroke="{color}" stroke-width="3"/>'
                      f'<text x="{76+i*132}" y="21">{label}</text>')
        previous = None
        for j, rounds in enumerate(reuse.ROUNDS):
            row = data[shape, 64, rounds, "direct", 7]
            if not row.get(field+"_n"):
                previous = None
                continue
            cx, cy = x(j), y(row[field])
            if previous:
                pieces.append(f'<path d="M{previous[0]} {previous[1]}L{cx} {cy}" stroke="{color}" stroke-width="2.5"/>')
            pieces.append(f'<circle cx="{cx}" cy="{cy}" r="4.2" fill="{color}"><title>'
                          f'{label}・{rounds:,} 回　{metric(row,field)} 倍</title></circle>')
            previous = cx, cy
    return "".join(pieces)+"</svg></div>"


def ratio(row, field):
    if not row.get(field+"_n"):
        return "—"
    return f'{metric(row,field)} ({row[field+"_wins"]}/{row[field+"_n"]})'


def summary_sentence(data, shape):
    rows = [data[shape, 64, r, "direct", 7] for r in reuse.ROUNDS]
    if any(row["seq_x_n"] != row["total"] or row["wall_seq_x_n"] != row["total"] for row in rows):
        return f'<p>時間窓 {WINDOWS[shape]} には未完了の組がある。下表の分母を参照。</p>'
    def rounds(field):
        values = [f'{s["rounds"]:,}' for s in rows if s[field] > 1]
        return "・".join(values)+" ラウンド" if values else "該当なし"
    return (f'<p><strong>時間窓 {WINDOWS[shape]}</strong>　7 スレッドの直接版が逐次 Rust より速かったのは、'
            f'処理時間で {rounds("seq_x")}、全体時間で {rounds("wall_seq_x")}。'
            f'1,024 ラウンドの処理の速度比は {metric(rows[-1], "seq_x")} 倍だった。</p>')


def compare_inputs(series, data):
    short = at(series["routing-tight-64"], "direct")
    repeat = data["tight", 64, 16, "direct", 7]
    long = [data[shape, 64, r, "direct", 7] for shape in WINDOWS for r in reuse.ROUNDS if r > 16]
    all_faster = all(s[field+"_wins"] == s["total"] for s in long for field in ("seq_x", "wall_seq_x"))
    note = ("64、256、1,024 ラウンドでは、両時間窓とも処理・全体の両方で全 6 入力が逐次版より速かった。"
            if all_faster else "")
    return (f'<p class="note">時間窓 12・16 ラウンドの処理比は本測定で {paired(short, "seq_x")}、'
            f'入力を変えた追試で {paired(repeat, "seq_x")}。{note}'
            'この結果から速度が逆転する厳密なラウンド数は決められない。</p>')


def section(points, summary, series):
    key = lambda row: (row["shape"], row["width"], row["rounds"], row["method"], row["workers"])
    data = {key(s): s for s in summary}
    require(len(data) == len(summary) == len(WIDTHS)*len(WINDOWS)*len(reuse.ROUNDS)*5, "incomplete follow-up")
    peak = {}
    for p in points:
        if p.get("rss_mib") is not None:
            peak[key(p)] = max(peak.get(key(p), 0), p["rss_mib"])
    top = max([1.5]+[ceil(row[field]*2)/2 for row in summary if row["method"] == "direct" and
               row["width"] == 64 and row["workers"] == 7 for field, _, _ in LINES if row.get(field+"_n")])
    graphs = "".join(graph(data, shape, top) for shape in WINDOWS)
    primary, all_rows = [], []
    for shape, window in WINDOWS.items():
        for width in WIDTHS:
            for r in reuse.ROUNDS:
                seq = data[shape, width, r, "seq", 1]
                group = [data[shape, width, r, "direct", p] for p in (1, 3, 5, 7)]
                d = group[-1]
                inputs = [window, f"{r:,}"]
                times = [metric(row, "process_ms", 3) for row in (seq, d)]
                if width == 64:
                    primary.append([*inputs, *times, ratio(d,"kernel_seq_x"), ratio(d,"seq_x"),
                                    f'{metric(d,"seq_x_q1")}–{metric(d,"seq_x_q3")}', ratio(d,"wall_seq_x"),
                                    fmt(peak.get(key(d)),1)])
                all_rows.append([window, width, f"{r:,}", *times, *[ratio(s,"seq_x") for s in group],
                                 ratio(d,"wall_seq_x"), metric(seq, "adopt_pct"), metric(seq, "improvement_pct"),
                                 fmt(peak.get(key(seq)), 1), fmt(peak.get(key(d)), 1)])
    main = table(["時間窓", "回", "逐次 ms", "直接 7 スレッド ms", "更新比", "処理比", "処理比 Q1–Q3",
                  "全体比", "最大 RSS MiB"], primary)
    more = table(["時間窓", "件 / 台", "回", "逐次 ms", "直接 7 スレッド ms", "逐次 ÷ 1 スレッド", "逐次 ÷ 3 スレッド",
                  "逐次 ÷ 5 スレッド", "逐次 ÷ 7 スレッド", "7 スレッド全体比", "採択 %", "削減 %", "逐次 RSS", "7 スレッド RSS"], all_rows)
    return f"""<section id="reuse"><h2>配送の追試　同じワーカーを長く使うとどうなるか</h2>
<p>512 台の同じ配送計画を続けて改善する。1 ラウンド 256 提案で毎回ペアを組み直し、16 回から 1,024 回へ延ばした。
ここでは逐次 Rust と直接更新を比較した。各長さで新しいプロセスを起動し、並列版はその中で一度だけワーカーを作る。
本測定と異なる 6 入力を使い、同じ入力の短い実行と長い実行で、共通する部分の候補列と費用列を照合した。</p>
<h3>64 件 / 台、7 ワーカーの場合</h3>
{"".join(summary_sentence(data, shape) for shape in WINDOWS)}
{compare_inputs(series, data)}
<p>同じ入力で逐次時間 ÷ 直接版の時間を求め、6 組の中央値を示す。1 倍の破線より上で直接版が速い。</p>
<div class="panel"><div class="plots">{graphs}</div></div>
{main}
<p class="muted">時間の列は処理時間の中央値。比の括弧内は逐次より速い組数 / 完了組数。
RSS は直接版 7 スレッドの全入力での最大値。処理比の四分位が 1 をまたぐ場合や勝敗が混在する条件は、入力による差に注意。</p>
<details><summary>全 40 条件で逐次版と直接版 1・3・5・7 スレッドを比較</summary>
<p>比は逐次時間 ÷ 各並列度での直接版の時間。全体比の列だけ初期化や検査も含む。採択と費用削減は逐次の中央値、
RSS は最大値で単位は MiB。{download(points)}</p>{more}</details>
<p>探索が進むと採択率が変わり、保存する提案・応答もラウンド数に比例して増える。
長さによる差には同期・メモリ利用・入力の変化が含まれる。この追試では長時間の STM 実行は測っていない。
<a href="local_search_evaluation.html#reuse">追試の条件</a></p></section>"""
