"""All paired ratios are computed per seed before taking medians."""
from collections import Counter, defaultdict
from html import escape

from ..overview import table
from ..records import BASE, encode, require
from ..report import number, stats, write_csv
from . import archive
from .check import arcs, select
from .matrix import AXES, CASES, HASHES, STM

TITLES = {"radio": "無線チャンネル割り当て", "routing": "配送経路の局所最適化"}
PHASES = dict(smoke="短縮試験", verify="逐次照合", pilot="予備測定", full="本測定",
              diagnostic="要求遅延", counts="内部処理の計数")
LABELS = {"seq": "逐次 Rust", "direct": "直接更新", "scan": "候補別走査",
          "ss-auto": "SS 自動", "ss-cell": "SS セル別", "ss-identity": "SS 恒等表", "tl2": "TL2"}
DIMENSIONS = (*AXES, "method", "workers")
FIXED = ("backend_id", "version_mode", "fallback", "identity", "groups", "group_words",
         "store_bytes", "context_bytes", "read_calls", "read_words", "write_words", "k",
         "read_bound", "write_bound", "generated_read_bound", "generated_write_bound")
EVENTS = ("changes", "attempts", "conflicts", "retry_limits", "capacity_failures", "requests",
          "committed", "rejected", "batches", "gain", "initial_cost", "final_cost")
METRICS = ("process_ms", "wall_ms", "init_ms", "post_ms", "init_process_ms", "generation_ms", "kernel_ms", "setup_ms",
           "rss_mib", "cpu_ms", "requests_s", "changes_s", "adopt_pct", "improvement_pct", "workers_min",
           "workers_max", *EVENTS, "p50_ns", "p99_ns", "ok_p50_ns", "ok_p99_ns", "samples",
           "cas_attempts", "validations", "scanned_entries", "cas_per_request", "validations_per_request",
           "scanned_per_request", "distinct_words_per_request")
PAIRS = ("speedup", "seq_x", "direct_x", "cell_x", "identity_x", "auto_x", "wall_speedup", "wall_seq_x",
         "init_process_speedup", "init_process_seq_x", "kernel_speedup", "kernel_seq_x", "scan_x")


def estimate(prefix):
    from .__main__ import location
    result = {}
    for case in CASES:
        _, rows = archive.read(location(prefix, case, "pilot"))
        require(all(r["status"] in ("ok", "retry_limit") for r in rows), "pilot failure")
        result[case] = archive.projection(case, rows)
    return result


def scan_breakdown(data):
    """One flat CSV row from a checked, successful SS diagnostic observation."""
    require(data["status"] == "ok" and data["method"].startswith("ss-"), "not a successful SS sample")
    row = select(data, (*DIMENSIONS, "seed", "initial_seed", *HASHES, "ss_variant", "ss_index_effective",
                        "backend_id", "version_mode", "groups", "group_words", "changes", "requests"))
    cs = data["counters"]
    totals = {**select(cs, ("cas_attempts", "validations", "scanned_entries")), **cs["scans"]}
    row.update(totals)
    row.update({name+"_per_request": n/data["requests"] for name, n in totals.items()})
    return row


def point(row):
    spec = row["job"]["spec"]
    p = dict(select(spec, DIMENSIONS), rep=row["job"]["rep"], seed=spec["seed"],
             initial_seed=spec["initial_seed"], status=row["status"], id=row["id"])
    if row["status"] == "timeout":
        p["elapsed_s"] = row["elapsed_s"]
        return p
    d, m = row["data"], row["metrics"]
    p.update({k: d.get(k) for k in (*FIXED, *HASHES, *EVENTS)})
    p.update(wall_ms=m["wall_ns"]/1e6, cpu_ms=m["cpu_us"]/1000, rss_mib=m["rss_kib"]/1024,
             init_ms=d["init_ns"]/1e6, generation_ms=d["generation_ns"]/1e6,
             kernel_ms=d["kernel_ns"]/1e6, process_ms=d["process_ns"]/1e6,
             setup_ms=(d["process_ns"]-d["generation_ns"]-d["kernel_ns"])/1e6,
             init_process_ms=(d["init_ns"]+d["process_ns"])/1e6, post_ms=d["post_ns"]/1e6,
             workers_min=min(d["worker_jobs"]), workers_max=max(d["worker_jobs"]),
             worker_jobs=encode(d["worker_jobs"]), costs=encode(d["costs"]))
    if d.get("failure"):
        p["failure"] = encode(d["failure"])
    if d.get("clock_ok"):
        for prefix, key in [("", "latency_ns"), ("ok_", "successful_latency_ns")]:
            for k in ("p50", "p99"):
                p[prefix+k+"_ns"] = d[key][k]
        p["samples"] = d["latency_ns"]["count"]
    if p["status"] == "ok":
        n = d["requests"]
        p.update(requests_s=1e9*n/d["process_ns"], changes_s=1e9*d["changes"]/d["process_ns"],
                 adopt_pct=100*d["changes"]/n,
                 improvement_pct=100*d["gain"]/d["initial_cost"] if d["initial_cost"] else 0)
        if "counters" in d and spec["method"] in STM:
            c = d["counters"]
            p.update(select(c, ("cas_attempts", "validations", "scanned_entries")))
            p.update(cas_per_request=c["cas_attempts"]/n,
                     validations_per_request=c["validations"]/n, scanned_per_request=c["scanned_entries"]/n)
            if d["case"] == "radio":
                p["distinct_words_per_request"] = d["read_words"]
            elif spec["method"] in ("ss-auto", "ss-identity"):
                p["distinct_words_per_request"] = 6*(d["width"]+1)+6+arcs(d)/n
    return p


def ratios(p, pairs):
    if p["status"] != "ok":
        return
    key = tuple(p[k] for k in (*AXES, "rep", "seed", "initial_seed"))
    n, method = p["workers"], p["method"]
    for label, (base, workers) in {
        "speedup": (method, 1), "seq_x": ("seq", 1), "direct_x": ("direct", n),
        "cell_x": ("ss-cell", n), "identity_x": ("ss-identity", n), "auto_x": ("ss-auto", n),
        "scan_x": ("scan", n)
    }.items():
        control = pairs.get((*key, base, workers))
        if control and control["status"] == "ok":
            p[label] = control["process_ms"]/p["process_ms"]
            if label in ("speedup", "seq_x"):
                for field in ("wall", "init_process", "kernel"):
                    p[field+"_"+label] = control[field+"_ms"]/p[field+"_ms"]


def summarize(rows, stage):
    points = [point(row) for row in rows]
    pairs, groups = {}, defaultdict(list)
    for p in points:
        key = tuple(p[k] for k in (*AXES, "rep", "seed", "initial_seed", "method", "workers"))
        require(key not in pairs, "duplicate sample")
        pairs[key] = p
        groups[tuple(p[k] for k in DIMENSIONS)].append(p)
    timed = stage in ("full", "pilot")
    if timed:
        for p in points:
            ratios(p, pairs)
    summary = []
    for key, group in sorted(groups.items()):
        ok = [p for p in group if p["status"] == "ok"]
        statuses = Counter(p["status"] for p in group)
        line = dict(zip(DIMENSIONS, key, strict=True))
        line.update(total=len(group), ok=len(ok), timeout=statuses["timeout"],
                    retry_limit=statuses["retry_limit"], capacity=statuses["capacity"],
                    clock_error=statuses["clock_error"])
        observed = [p for p in group if p["status"] != "timeout"]
        line.update(observed_runs=len(observed),
                    retry_limit_requests=sum(p["retry_limits"] for p in observed) if observed else None,
                    capacity_failure_requests=sum(p["capacity_failures"] for p in observed) if observed else None)
        for name in FIXED:
            fields = {p[name] for p in group if name in p}
            require(len(fields) <= 1, "implementation changed inside comparison")
            line[name] = next(iter(fields), None)
        for name in (*METRICS, *PAIRS):
            if name in ("retry_limits", "capacity_failures"):
                continue
            series = [p[name] for p in ok if p.get(name) is not None]
            if not timed and (name.endswith("_ms") or name in ("requests_s", "changes_s")):
                continue
            if name in PAIRS:
                line[name+"_n"] = len(series)
                line[name+"_wins"] = sum(v > 1 for v in series)
            if series:
                line[name], line[name+"_q1"], line[name+"_q3"] = stats(series)
        summary.append(line)
    return points, summary


def report(plan, rows, destination):
    case, stage = plan["case"], plan["stage"]
    points, summary = summarize(rows, stage)
    destination.mkdir(exist_ok=True, parents=True)
    write_csv(destination/"samples.csv", points)
    write_csv(destination/"summary.csv", summary)
    if stage == "counts":
        scans = [scan_breakdown(row["data"]) for row in rows if row["status"] == "ok"
                 and "scans" in row["data"]["counters"]]
        if scans:
            write_csv(destination/"scans.csv", scans)
    timing = stage in ("full", "pilot")
    columns = (["process_ms", "speedup", "seq_x", "kernel_ms", "wall_ms", "init_ms", "post_ms", "rss_mib"]
               if timing else {"counts": ["cas_per_request", "validations_per_request", "scanned_per_request"],
                               "diagnostic": ["p50_ns", "p99_ns", "samples"]}.get(stage, []))
    labels = {"kernel_ms": "更新 ms", "process_ms": "処理 ms", "speedup": "同方式1 スレッド比", "seq_x": "逐次比", "wall_ms": "全体 ms",
              "init_ms": "初期化 ms", "post_ms": "事後検査 ms", "rss_mib": "RSS MiB",
              "cas_per_request": "CAS / 件", "validations_per_request": "検証 / 件",
              "scanned_per_request": "走査項目 / 件", "p50_ns": "p50 ns", "p99_ns": "p99 ns", "samples": "標本数"}
    def value(s, field):
        result = number(s.get(field))
        if field in PAIRS:
            result += f' ({s[field+"_n"]}/{s["total"]})'
        return result
    items = []
    for s in summary:
        items.append([s["width"], s["choices"] if case == "radio" else s["shape"], s["rounds"],
                      LABELS[s["method"]], s["workers"], f'{s["ok"]}/{s["total"]}',
                      *[value(s,k) for k in columns], number(s.get("changes")),
                      number(s.get("conflicts")), f'{s["improvement_pct"]:.4f}' if "improvement_pct" in s else "—"])
    headers = ["次数" if case == "radio" else "件 / 台", "候補数" if case == "radio" else "時間窓",
               "ラウンド", "方式", "スレッド", "完了", *[labels[k] for k in columns], "採択", "競合", "費用削減 %"]
    status = "　".join(f"{escape(k)} {v:,}" for k, v in sorted(Counter(r["status"] for r in rows).items()))
    title = TITLES[case]+(" · ラウンド数の追試" if "main_final" in plan["metadata"] else "")+" · "+PHASES[stage]
    note = ("処理は候補生成から全更新と同期の終了まで。全体はプロセス開始から終了まで。"
            "比は各入力で対照の処理時間を対象の処理時間で割り、1 倍を超えれば対象が速い。"
            if timing else "照合・診断と本測定を分離した。ここで得た時間を本測定の速度比に含めない。")
    html = f"""<!doctype html><html lang="ja"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title><style>{(BASE/"style.css").read_text()}</style>
<header><div><div><div class="kicker">EffectSTM · {escape(plan['metadata']['run'])}</div>
<h1>{title}</h1><p>{status}</p></div></div></header>
<main><section><h2>同じ入力・更新順での比較</h2><p>{note}</p>
<p>表は成功分の中央値。比の括弧内は双方が完了した組数と予定数。全試行の記録と、対ごとの比の中央値・四分位・組数を CSV に収録した。
欠測・適用外は — と記す。費用削減率は初期値を基準とする。</p>
<p><a href="summary.csv">集計 CSV</a>　<a href="samples.csv">測定点 CSV</a>　
<a href="manifest.json">計画</a>　<a href="runs.jsonl">全記録</a>　<a href="checks/final.json">検査記録</a></p>
{table(headers,items)}</section></main></html>"""
    (destination/"report.html").write_text(html+"\n")
