"""Build one interactive report directly from the verified rows, never from hand-edited tables."""
from collections import Counter
from html import escape
from statistics import median

from ..overview import table
from ..records import decode, encode, file_hash, require
from . import archive
from .check import select
from .matrix import CASES, STAGES, STM
from .report import LABELS, PHASES, summarize

HEADLINES = ("radio-32-128", "routing-tight-128", "routing-loose-128")
FIELDS = ("process_ms", "kernel_ms", "init_process_ms", "wall_ms", "generation_ms",
          "setup_ms", "post_ms", "init_ms", "rss_mib", "cpu_ms", "requests_s", "changes_s", "conflicts",
          "speedup", "seq_x", "direct_x", "identity_x", "cell_x", "auto_x", "scan_x", "kernel_speedup", "kernel_seq_x",
          "init_process_speedup", "init_process_seq_x", "wall_speedup", "wall_seq_x")
KEYS = ("method", "workers")
SAMPLE_FIELDS = (*KEYS, "seed", "initial_seed", "status", "requests", "rejected", "changes", "attempts",
                 "retry_limits", "capacity_failures", "initial_cost", "final_cost", "adopt_pct",
                 "improvement_pct", *FIELDS)
SUMMARY_FIELDS = (*KEYS, "total", "ok", "timeout", "retry_limit", "capacity", "clock_error",
                  "retry_limit_requests", "capacity_failure_requests", "store_bytes", "context_bytes",
                  "groups", "group_words", "backend_id", "version_mode", "fallback", "identity",
                  "read_words", "write_words", "read_calls",
                  "changes", "adopt_pct", "initial_cost", "final_cost", "improvement_pct",
                  *(key+s for key in FIELDS for s in ("", "_q1", "_q3", "_n", "_wins")))
COUNT_FIELDS = (*KEYS, "seed", "initial_seed", "status", "rounds", "distinct_words_per_request", "write_words", "read_words",
                "read_calls", "cas_per_request", "validations_per_request", "scanned_per_request")
DIAG_FIELDS = (*KEYS, "seed", "initial_seed", "status", "rounds", "samples", "p50_ns", "p99_ns", "ok_p50_ns", "ok_p99_ns")


def code(d):
    middle = d["choices"] if d["case"] == "radio" else d["shape"]
    return f'{d["case"]}-{middle}-{d["width"]}'


def title(d):
    if d["case"] == "radio":
        return f'無線　{d["width"]} 近隣局 × {d["choices"]} ch'
    window = 12 if d["shape"] == "tight" else 96
    return f'配送　{d["width"]} 件 / 台・時間窓 {window}'


def group_data(series, name, data):
    for row in data:
        group = series.setdefault(code(row), dict(title=title(row), **select(row,
            ("case", "size", "choices", "width", "shape"))))
        if name in ("summary", "samples"):
            require(group.setdefault("rounds", row["rounds"]) == row["rounds"], "mixed horizons")
        group.setdefault(name, []).append(row)


def collect(prefix):
    from .__main__ import location
    env = build = None
    status = {}
    stages = []
    series = {}
    inventory = {}
    for case in CASES:
        for stage in STAGES:
            path = location(prefix, case, stage)
            plan, rows = archive.read(path)
            meta = plan["metadata"]
            if env is None:
                env, build = meta["environment"], meta["binding"]
            require(env == meta["environment"] and build == meta["binding"], "different builds or hosts")
            require(plan["case"] == case and plan["stage"] == stage, "wrong stage or application")
            status[case, stage] = Counter(r["status"] for r in rows)
            inventory[case+"-"+stage] = dict(manifest=plan["checksum"],
                                              final=file_hash(path/"checks/final.json"))
            if stage in ("full", "counts", "diagnostic"):
                points, summary = summarize(rows, stage)
                if stage == "full":
                    group_data(series, "summary", summary)
                    group_data(series, "samples", points)
                    group_data(series, "quality", [p for p in points if p["method"] == "seq"])
                elif stage == "counts":
                    group_data(series, "counts", [p for p in points if p["method"] in STM])
                else:
                    group_data(series, "diagnostic", points)
    for stage in STAGES:
        combined = status["radio", stage]+status["routing", stage]
        stages.append([PHASES[stage], *(f'{status[k,stage]["ok"]:,} / {status[k,stage].total():,}' for k in CASES),
                       combined["retry_limit"], combined["capacity"], combined["timeout"], combined["clock_error"]])
    require(len(series) == 22, "missing experimental conditions")
    return series, env, build, stages, inventory


def packed(series):
    specs = {"summary": SUMMARY_FIELDS, "samples": SAMPLE_FIELDS, "counts": COUNT_FIELDS,
             "diagnostic": DIAG_FIELDS}
    output = {}
    for key, group in series.items():
        data = select(group, ("title", "case", "size", "choices", "width", "shape", "rounds"))
        data["index"] = key
        for name, fields in specs.items():
            ordered = sorted(group[name], key=lambda d: (list(LABELS).index(d["method"]),
                                                          d.get("workers", 1), d.get("seed", 0)))
            data[name] = [[p.get(field) for field in fields] for p in ordered]
        data["quality"] = [[p["seed"], decode(p["costs"])] for p in group["quality"] if p["status"] == "ok"]
        output[key] = data
    return encode(dict(fields=specs, groups=output, labels=LABELS)).replace("<", "\\u003c")


def fmt(value, digits=2):
    if value is None:
        return "—"
    if 0 < abs(value) < 0.1:
        return f"{value:.3g}"
    if 0 < abs(value-1) < 0.005:
        return f"{value:.5g}"
    return f"{value:,.{digits}f}"


def metric(row, name, digits=2):
    return fmt(row.get(name), digits)


def at(g, method, workers=7):
    matches = [p for p in g["summary"] if (p["method"], p["workers"]) == (method, workers)]
    require(len(matches) == 1, "missing or duplicate method")
    return matches[0]


def fair(g, method, workers, name, inverse=False):
    values = [p[name] for p in g["samples"] if p["method"] == method and p["workers"] == workers
              and p.get(name) is not None]
    return median([1/x for x in values] if inverse else values) if values else None


def paired(s, field):
    if not s.get(field+"_n"):
        return "—"
    return f'{metric(s,field)} 倍 ({s[field+"_wins"]}/{s[field+"_n"]} 勝)'


def headline(group):
    target = at(group, "ss-auto")
    direct = at(group, "direct")
    ratio = fair(group, "ss-auto", 7, "seq_x", inverse=True)
    timing = [at(group, "ss-auto", 1), target, at(group, "seq", 1), direct]
    times = "".join(f'<div><dt>{label}</dt><dd>{metric(d,"process_ms",3)} ms</dd></div>'
                    for label, d in zip(("SS 自動・1 スレッド", "SS 自動・7 スレッド", "逐次 Rust", "直接更新・7 スレッド"),
                                        timing, strict=True))
    lo, hi = (metric(target, name) for name in ("speedup_q1", "speedup_q3"))
    return f"""<article><h3>{escape(group["title"])}</h3>
<div class="stat">{metric(target,"speedup")} 倍<span>SS 自動の 1 スレッド比　四分位 {lo}–{hi}</span></div>
<dl>{times}</dl>
<p>直接更新 7 スレッドの処理速度は逐次 Rust の <strong>{metric(direct,"seq_x")} 倍</strong>。</p>
<p>SS 自動 7 スレッドの所要時間は逐次 Rust の <strong>{fmt(ratio)} 倍</strong>。</p>
<p class="muted">逐次より速い組　SS 自動 {target["seq_x_wins"]} / {target["seq_x_n"]}　
直接 {direct["seq_x_wins"]} / {direct["seq_x_n"]}</p></article>"""


def primary_tables(series):
    comparison, costs = [], []
    for key in HEADLINES:
        g = series[key]
        s = at(g, "ss-auto")
        native = at(g, "direct")
        comparison.append([g["title"], paired(s, "kernel_speedup"), paired(s, "speedup"),
                           paired(s, "init_process_speedup"), paired(s, "wall_speedup"),
                           paired(native, "seq_x"), paired(native, "kernel_seq_x")])
        seq = at(g, "seq", 1)
        costs.append([g["title"], f'{seq["ok"]}/{seq["total"]}', metric(seq, "initial_cost", 1),
                      metric(seq, "final_cost", 1), metric(seq, "improvement_pct", 4)+" %",
                      metric(seq, "changes", 1), metric(seq, "adopt_pct")+" %"])
    return (table(["入力", "SS 更新", "SS 処理", "SS 初期化＋処理", "SS 全体",
                   "直接版の処理 / 逐次比", "直接版の更新 / 逐次比"], comparison),
            table(["入力", "完了", "初期費用", "終了時費用", "削減率", "採択数", "採択率"], costs))


def grid(series):
    lines = []
    for g in series.values():
        ss, native, tl2 = (at(g, m) for m in ("ss-auto", "direct", "tl2"))
        seq = at(g, "seq", 1)
        lines.append([g["title"], metric(seq, "process_ms", 3), metric(native, "process_ms", 3),
                      metric(ss, "process_ms", 3), metric(tl2, "process_ms", 3), metric(ss, "speedup"),
                      metric(ss, "seq_x"), metric(native, "seq_x"), metric(ss, "cell_x"),
                      f'{ss["speedup_n"]} / {ss["total"]}'])
    return table(["入力", "逐次 ms", "直接 ms", "SS 自動 ms", "TL2 ms", "SS 1 スレッド比", "SS 逐次比",
                  "直接 逐次比", "SS セル別比", "SS 1 スレッド比の組数"], lines)


def setup(env, build):
    limits = {(p["scaling_min_freq"], p["scaling_max_freq"]) for p in env["policies"].values()}
    policy = "、".join(f"{int(lo)/1e6:g}–{int(hi)/1e6:g} GHz" if lo != hi else f"{int(lo)/1e6:g} GHz"
                        for lo,hi in sorted(limits))
    proof = build["audit"]["inputs"]
    return table(["項目", "記録"], [
        ["機材", env["model"]+" · "+env["mem_total"]],
        ["OS", env["os"]+" · Linux "+env["kernel"]],
        ["ワーカー", "2・4・6・8・10・12・14 の先頭から配置。CPU 0 は制御用。SMT 無効"],
        ["周波数設定", "各 CPU の設定値 "+policy+"。実効周波数は測定していない"],
        ["ビルド", proof["rustc"].splitlines()[0]+" · release · 64 ビット版 · 最大 8 試行"],
        ["計時", env["clocksource"].upper()+" · Rust Instant / CLOCK_MONOTONIC_RAW · 遅延は校正済み RDTSCP"],
        ["測定時の Git", build["revision"]],
        ["ビルド記録 SHA-256", build["audit"]["checksum"]]])



def summarize_outcomes(series):
    lines = []
    for case, name in (("radio", "無線"), ("routing", "配送")):
        all_groups = [g for g in series.values() if g["case"] == case]
        complete, parallel, absolute, direct = [], 0, 0, 0
        for g in all_groups:
            ss, atomic = at(g, "ss-auto"), at(g, "direct")
            if ss["speedup_n"] == ss["seq_x_n"] == atomic["seq_x_n"] == ss["total"]:
                complete.append(g)
                parallel += ss["speedup"] > 1
                absolute += ss["seq_x"] > 1
                direct += atomic["seq_x"] > 1
        n = len(complete)
        text = (f"全 {n} 条件" if n == len(all_groups) else f"全組が完了した {n} 条件")
        lines.append(f"<strong>{name}</strong>　{text}のうち、SS 自動で 1 スレッドから 7 スレッドへ増やして処理が速くなったのは {parallel} 条件。"
                     f"逐次 Rust より速かったのは SS 自動で {absolute} 条件、直接更新で {direct} 条件。")
    return "<p>"+"</p><p>".join(lines)+"</p>"


def count_notes(series):
    lines = []
    for key in HEADLINES[:2]:
        g = series[key]
        counts = {x["method"]: x for x in g["counts"]}
        auto, cell, same = [counts[name] for name in ("ss-auto", "ss-cell", "ss-identity")]
        if g["case"] == "radio":
            text = (f'異なる読取対象は {metric(auto,"distinct_words_per_request",0)} 語。'
                    f'近隣局を繰り返し読むと、1 提案あたりの検証は通常の SS で {metric(auto,"validations_per_request",1)} 回、'
                    f'恒等表で {metric(same,"validations_per_request",1)} 回だった。'
                    f'ログで調べた項目は通常の SS で {metric(auto,"scanned_per_request",0)} 件、'
                    f'恒等表でも {metric(same,"scanned_per_request",0)} 件だった。')
        else:
            text = (f'距離表の重複を除くと、1 提案あたりの読取は平均 {metric(auto,"distinct_words_per_request",1)} 語。'
                    f'検証はセル別で {metric(cell,"validations_per_request",1)} 回、自動で {metric(auto,"validations_per_request",1)} 回。'
                    f'ログで調べた項目はセル別で {metric(cell,"scanned_per_request",0)} 件、自動で {metric(auto,"scanned_per_request",0)} 件だった。'
                    f'採択 1 件のロック取得はそれぞれ 10 回と 4 回。')
        lines.append(f'<p><strong>{g["title"]}</strong>　{text}</p>')
    lines.append('<p>繰り返し同じ版を読む無線では、恒等表を使うと再検証が減る。配送では異なる版が多く、'
                 '訪問と集計の行単位で版を共有すると検証とロック取得の回数が減る。'
                 'どちらも読み取りのたびにログを調べるため、並列実行で競合しなくても費用が残る。</p>')
    return "".join(lines)


def render(prefix, series, env, build, stages, inventory):
    from . import findings, supplement
    from .document import HERE, page
    stages, inventory = list(stages), dict(inventory)
    primary, costs = primary_tables(series)
    additional = supplement.collect(prefix, env, build, stages, inventory, series)
    body = (HERE/"results.html.in").read_text()
    index = table(["対象・段階", "予定表", "検査記録"],
                  [[k, v["manifest"], v["final"]] for k, v in inventory.items()])
    for key, value in dict(INTRO=summarize_outcomes(series), PRIMARY=primary, QUALITY=costs,
                           REUSE=additional, FINDINGS=findings.render(series),
                           HEADLINES="".join(headline(series[k]) for k in HEADLINES),
                           COUNTS=count_notes(series), SCALING=findings.read_scaling(series),
                           GRID=grid(series), SETUP=setup(env, build),
                           STAGES=table(["段階", "無線", "配送", "試行上限", "容量不足", "時間切れ", "時計不合格"], stages),
                           PREFIX=escape(prefix), INVENTORY=index, SCRIPT=(HERE/"view.js").read_text(),
                           DATA=packed(series)).items():
        marker = "@"+key+"@"
        require(body.count(marker) == 1, "report marker mismatch")
        body = body.replace(marker, value)
    nav = [("#main", "主な結果"), ("#findings", "逐次との比較"), ("#explore", "速度比較"),
           ("#reuse", "配送の追試"), ("#quality", "解の改善"),
           ("#logs", "読取と検証"), ("#latency", "遅延"), ("#all", "全条件"),
           ("#checks", "検査"), ("local_search_evaluation.html", "実験計画")]
    return page("実測結果", "無線と配送の更新を<br>7 コアで分担する",
                "同じ提案から同じ解を得るまでの時間を比較した。SS-STM 内での並列化の効果と、逐次 Rust に対する速度差を分けて示す。",
                nav, body)
