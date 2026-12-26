"""Paired end-to-end comparisons, cutoffs and offline plots from saved observations."""
from collections import Counter, defaultdict
import csv
from html import escape
from itertools import chain
from pathlib import Path
from statistics import median, quantiles

from .records import BASE, decode, encode, read, require

AXES = ("case", "size", "shape", "distribution", "clock", "prob", "batch", "method", "workers", "copies")
LABELS = {"remesh": "Honeycomb 上流アプリ remesh", "graph": "確率的グラフ書き換え", "honeycomb": "Honeycomb の辺反転", "external": "外部シミュレータ"}
PHASES = {"memory":"プロセス群のメモリ診断", "full": "本測定", "pilot": "予備測定", "smoke": "短縮試験", "batch": "組の上限の選定",
          "diagnostic": "遅延診断", "verify": "逐次照合"}
RATIOS = ("baseline", "speedup", "cell", "identity", "no_stm", "ss_auto")
METRICS = ("group_rss_mib", "memory_samples", "observed_processes", "swap_ms", "wall_ms", "process_ms", "init_ms", "rss_mib", "cpu_ms", "changes", "requests", "requests_s",
           "changes_s", "rejection_pct", "trajectories_s", "attempts", "conflicts", "retry_limits",
           "convert_in_ns", "convert_out_ns", "search_ns", "update_ns", "verify_ns",
           "stages", "batches", "mean_width", "generation_ns", "planning_ns", "execution_ns",
           "barrier_ns", "publish_ns", "min_angle", "p05", "below", "excess", "passes",
           "p50_ns", "p99_ns", "success_p50_ns", "success_p99_ns", "samples", "success_samples",
           "store_bytes", "scratch_bytes", "context_bytes", "candidate_bytes", "groups", "group_words",
           "geometry", "surface", "stale", "adjacent_pairs", "adjacent_overlap", "unanswered")


def ratio(x, y):
    return x/y if x is not None and y else None


def point(row, clock):
    job = row["job"]
    copies = job["copies"]
    spec = job["spec"]
    result = {k: spec.get(k) for k in AXES}
    result.update(copies=copies, id=row["id"], rep=job["rep"], seed=spec["seed"],
                  initial_seed=spec.get("initial_seed"), status=row["status"])
    if row["status"] == "timeout":
        return result
    if "group_rss" in row:
        sample = row["group_rss"]
        result.update(group_rss_mib=ratio(sample["max_sum_kib"],1024), memory_samples=sample["samples"],
                      observed_processes=sample["max_processes"])
    metrics = row["metrics"]
    records = row["results"]
    data = records[0]
    total = metrics["wall_ns"]
    result.update(wall_ms=total/1e6, cpu_ms=metrics["cpu_us"]/1000, rss_mib=metrics["rss_kib"]/1024,
                  trajectories_s=copies*1e9/total if row["status"] == "ok" and spec["case"] in ("social","chain","branch") else None,
                  version_mode=data.get("version_mode"), fallback=data.get("fallback"))
    for k in ("requests", "changes", "attempts", "conflicts", "retry_limits", "rejected"):
        if all(d.get(k) is not None for d in records):
            result[k] = sum(d[k] for d in records)
    if copies > 1:
        return result
    if spec["case"] == "remesh":
        result["swap_ms"] = 1000*sum(data["swap_seconds"])
    for k in METRICS:
        if k in data:
            result[k] = data[k]
    result["process_ms"] = ratio(data.get("process_ns"), 1e6)
    result["init_ms"] = ratio(data.get("init_ns"), 1e6)
    result["changes_s"] = ratio(data["changes"]*1e9, data.get("process_ns")) if data.get("changes") is not None else None
    result["mean_width"] = ratio(data.get("requests"), data.get("stages"))
    if data.get("requests"):
        result["rejection_pct"] = 100*data["rejected"]/data["requests"]
        result["requests_s"] = ratio(data["requests"]*1e9, data.get("process_ns"))
    if data.get("quality"):
        result.update({k: data["quality"][-1][k] for k in ("min_angle", "p05", "below", "excess")})
    if clock is not None:
        if "error" in clock:
            result["status"] = "clock_rejected"
            result["clock_error"] = clock["error"]
        else:
            for name, src, alt in (("", "latency", "latency_ns"),
                                   ("success_", "success_latency", "successful_latency_ns")):
                d = data.get(src) or data[alt]
                for q in ("p50", "p99"):
                    result[name+q+"_ns"] = d.get(q, d.get(q+"_ns"))
                result[name+"samples"] = d.get("count", d.get("samples"))
            require(result["samples"] == clock["samples"] == data["requests"], "latency count")
    return result


def stats(values):
    v = [x for x in values if x is not None]
    if not v:
        return [None, None, None]
    lo, _, hi = quantiles(v, n=4, method="inclusive") if len(v) > 1 else [v[0]]*3
    return [median(v), lo, hi]


def aggregate(rows, clocks=None, timings=True):
    points = [point(r, (clocks or {}).get(r["id"])) for r in rows]
    pairs = {}
    groups = defaultdict(list)
    for p in points:
        key = tuple(p[k] for k in AXES)
        require((key, p["rep"]) not in pairs, "duplicate sample")
        groups[key].append(p)
        pairs[key, p["rep"]] = p
    summary = []
    for key, group in groups.items():
        entry = dict(zip(AXES, key, strict=True))
        status = Counter(p["status"] for p in group)
        success = [p for p in group if p["status"] == "ok"]
        entry.update(planned=len(group), ok=len(success), reasons=encode(dict(status)))
        for field in ("version_mode", "fallback"):
            entry[field] = " / ".join(sorted(set(str(p[field]) for p in group if p.get(field)))) or None
        measured = [p for p in group if p["status"] == "ok" or
                    (p["case"] == "h1" and p["status"] == "retry_limit")]
        entry["measured"] = len(measured)
        # Totals over recorded requests include incomplete graph trajectories.
        limits = [p["retry_limits"] for p in group if p.get("retry_limits") is not None]
        entry["limit_runs"] = status["retry_limit"] if limits else None
        entry["limit_requests"] = sum(limits) if limits else None
        observed = [p["observed_processes"] for p in group if "observed_processes" in p]
        if observed:
            entry["observed_processes_min"] = min(observed)
            entry["observed_processes_max"] = max(observed)
            entry["rss_observations"] = sum(p.get("group_rss_mib") is not None for p in group)
        for field in ("wall_ms", "rss_mib"):
            entry["observed_"+field] = stats(p.get(field) for p in group)[0]
        for metric in METRICS:
            entry[metric] = stats(p.get(metric) for p in measured)[0]
        baseline = {"remesh": "upstream", "h1": "fast", "h2": "upstream"}.get(entry["case"], "seq")
        for label, control in zip(RATIOS, (baseline, entry["method"], "ss-cell",
                                          "ss-identity", "direct", "ss-auto"), strict=True):
            workers = 1 if label == "speedup" or control == "seq" else entry["workers"]
            if control == "fast" and entry["method"] == "seq":
                workers = 1
            peer = (*key[:-3], control, workers, entry["copies"])
            values = []
            for p in success:
                base = pairs.get((peer, p["rep"]))
                if not timings or not base or base["status"] != "ok" or peer == key:
                    continue
                if label == "speedup" and p["copies"] > 1:
                    continue
                if label in ("identity", "cell") and (entry["method"] != "ss-auto" or not p.get("groups")):
                    continue
                if label == "no_stm" and entry["method"] != "ss-auto":
                    continue
                p[label+"_ratio"] = base["wall_ms"]/p["wall_ms"]
                values.append(p[label+"_ratio"])
            entry[label+"_pairs"] = len(values)
            entry[label+"_ratio"], entry[label+"_q1"], entry[label+"_q3"] = stats(values)
        summary.append(entry)
    return sorted(summary, key=lambda d: tuple(d[k] for k in AXES)), points


def write_csv(path, rows):
    keys = list(dict.fromkeys(chain.from_iterable(rows)))
    with path.open("w", newline="") as fp:
        out = csv.writer(fp, lineterminator="\n")
        out.writerow(keys)
        for row in rows:
            out.writerow([row[k] if row.get(k) is not None else "NA" for k in keys])


def number(x):
    if x is None:
        return "—"
    if isinstance(x, str):
        return escape(x)
    return f"{x:,.4g}" if abs(x) < 1000 else f"{x:,.0f}"


def label(d):
    k = d["case"]
    if k == "remesh":
        return "上流 shape.vtk · 2 周"
    if k.startswith("h"):
        return f'{k.upper()} · {d["size"]}² · {d["shape"]} · {d["distribution"]}'
    if k == "social":
        k += f' · p={d["prob"]/2:g}'
    return f'{k} · {d["size"]} · {d["shape"]} · {d["clock"]} · B={d["batch"]}'


def report(plan, rows, summary, points, curves):
    stage, target = plan["stage"], plan["target"]
    title = LABELS[target]
    counts = Counter(p["status"] for p in points)
    med = plan["metadata"]
    env = med["environment"]
    def display(d):
        if target == "external":
            return ("単一軌道　" if d["copies"] == 1 else "複数軌道　") + label(d)
        return label(d)

    labels = sorted(set(display(d) for d in summary))
    choices = "".join(f'<option>{escape(s)}</option>' for s in labels)
    reasons = " ・ ".join(f"{escape(k)} {v:,}" for k, v in sorted(counts.items()))
    baseline = {"honeycomb": "H1 は fast-stm、H2 は上流版", "external": "逐次 Rust",
                "remesh": "上流 remesh の元の swap 経路", "graph": "段階分けなしの逐次 Rust"}[target]
    body = []
    for d in summary:
        n = d["copies"] if d["copies"] > 1 else d["workers"]
        attrs = f'data-input="{escape(display(d))}" data-method="{d["method"]}"'
        cells = [display(d), d["method"], str(n), f'{d["ok"]}/{d["planned"]}', d["measured"], d["wall_ms"],
                 d["process_ms"], d["rss_mib"], d["group_rss_mib"], d["baseline_ratio"], d["speedup_ratio"],
                 d["cell_ratio"], d["changes"], d["trajectories_s"] if target == "external" else d["changes_s"],
                 d["rejection_pct"], d["limit_runs"], d["limit_requests"], d["p99_ns"], d["groups"], d["group_words"],
                 d["observed_wall_ms"], d["observed_rss_mib"], d["reasons"]]
        body.append(f'<tr {attrs}>' + "".join(
            f'<td class="{"numeric" if i>1 else ""}">{number(x)}</td>' for i,x in enumerate(cells)) + "</tr>")
    methods = sorted(set(s["method"] for s in summary))
    chart = [dict(label=display(s), method=s["method"], workers=s["workers"], copies=s["copies"],
                  time=s["wall_ms"], speed=s["speedup_ratio"], rss=s["rss_mib"],
                  cell=s["cell_ratio"], direct=s["no_stm_ratio"], baseline=s["baseline_ratio"],
                  rate=s["trajectories_s"], ok=s["ok"], measured=s["measured"],
                  process=s["process_ms"], p99=s["p99_ns"], memory=s["group_rss_mib"]) for s in summary]
    first = next((c["label"] for c in chart if c["time"] is not None and
                  (target != "honeycomb" or ("H2" in c["label"] and "jitter" in c["label"]))), labels[0])
    quality = "" if not curves else '<h3>走査ごとの品質</h3><div id="curve"></div><p class="muted">各点は走査終了時の許容差超過量。初期状態を 100% とし、点線は入力ごとの到達基準。横軸は処理開始からの経過 ms。全走査は quality.csv に記録。</p>'
    payload = encode(dict(chart=chart, curves=curves, first=first)).replace("<", "\\u003c")
    warning = "" if stage == "full" else '<p class="note warn">この記録は'+PHASES[stage]+'です。本測定の倍率には含めません。</p>'
    unit = "軌道/秒" if target == "external" else "変更/処理秒"
    metrics = {"time":"全体の実時間 (ms)", "rss":"最大 RSS (MiB)", "process":"処理 (ms)",
               "baseline":"対照比 (倍)", "speed":"1 人比 (倍)", "cell":"セル別比 (倍)",
               "direct":"非 STM 比 (倍)", "rate":"完了軌道/秒", "memory":"群 RSS (MiB)", "p99":"p99 (ns)"}
    options = "".join(f'<option value="{k}">{v}</option>' for k,v in metrics.items()
                      if any(c[k] is not None for c in chart) and
                      (k != "rate" or target == "external"))
    focus = {
        "remesh": "上流の shape.vtk を 1 コアで 2 周処理した。座標と接続を含む CMAP の全バイトを照合。SS の update_ns は変換先の生成、スレッド起動、更新、スナップショットを含む。初期化・処理の分離は NA。",
        "honeycomb": "H1 の全件応答には一部の要求が上限に達した実行も含める。時間比は上限なしの完了対だけを使う。H2 は上流カーネルを呼ぶ専用の評価ループ。各走査の開始時に候補を固定し、最終出力への変換と検査も計時する。",
        "graph": "処理には候補ごとのハッシュ更新を含む。中断した軌道は初期状態から再開が必要。1 人比は同じ実装での並列化の効果を示す。",
        "external": "1 コアは 1 軌道。3・5・7 コアは各コアに独立な 1 軌道を割り当てた一括処理。全体 ms は全軌道が完了するまでの時間。外部ツールは変換と起動、内部方式は候補ごとのハッシュ更新を含む。"
    }[target]
    return f"""<!doctype html>
<html lang="ja"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} ｜ {PHASES[stage]} · EffectSTM</title><style>{(BASE / "style.css").read_text()}
header>div{{grid-template-columns:1fr}}.bars{{display:grid;gap:.5em}}.bar{{display:grid;grid-template-columns:8.8em 1fr 6em;gap:.4em;align-items:center;font-size:.9em}}.bar i{{height:1.05em;border-radius:2px;background:#487286}}.bar b{{text-align:right}}.bar .highlight{{background:#00846e}}#curve svg{{width:100%;max-width:900px}}#grid table{{min-width:1550px}}#grid td:first-child{{min-width:15em}}
</style></head><body id="top"><header><div><div><span class="kicker">EFFECTSTM　/　{PHASES[stage]}　/　{escape(med['run'])}</span><h1>{title}</h1>
<p>{escape(env["model"])} · {escape(env["os"])} · HPET · 3.2 GHz 設定</p></div></div></header>
<nav><div><a href="#overview">記録</a><a href="#plot">比較図</a><a href="#grid">条件別の表</a><a href="#method">集計方法</a><a href="summary.csv">CSV</a><a href="samples.csv">全測定点</a></div></nav>
<main><section id="overview">{warning}<div class="cards"><article><div class="tag">予定との照合</div>
<div class="stat">{len(rows):,}<span> / {plan["count"]:,} 件</span></div>入力・方式・配置・反復を照合済み</article>
<article><div class="tag">正常完了</div><div class="stat">{counts["ok"]:,}<span>件</span></div>{reasons}</article>
<article><div class="tag">入力条件</div><div class="stat">{len(labels)}<span>種類</span></div>測定方式は {len(methods)} 種類</article></div></section>
<p class="note">{focus}</p><section id="plot"><h2>同じ入力で比較する</h2><div class="panel"><label>入力<select id="inputs">{choices}</select></label>
<label>指標<select id="metric">{options}</select></label>
<div id="plotbody" class="bars"></div>{quality}<p class="muted">棒は集計対象の中央値。— は未完了または適用外。数字は使用コア数。</p></div></section>
<section id="grid"><h2>条件別の結果</h2><label>方式<select id="methods"><option value="">すべて</option>{''.join(f'<option>{s}</option>' for s in methods)}</select></label>
<label><input type="checkbox" id="limit" checked>図と同じ入力だけ表示</label>
<p class="muted">表は横にスクロールできます。上限ありは該当する実行数、上限要求計は中断までに記録した要求も含む総数です。末尾の観測値は未達・初期達成・上限到達も含む、記録のある実行の中央値です。</p>
<div class="scroll"><table><thead><tr>{''.join(f'<th>{s}</th>' for s in ('入力', '方式','コア','完了','集計数','全体 ms','処理 ms','RSS MiB','群 RSS MiB','対照比','1 人比','セル別比','変更数',unit,'棄却 %','上限あり','上限要求計','p99 ns','群','共有語','観測 ms','観測 MiB','終了理由別件数'))}</tr></thead>
<tbody>{''.join(body)}</tbody></table></div></section>
<section id="method"><h2>集計方法と限界</h2>
<p>対照は {baseline}。同じ条件・反復が両方とも正常完了した場合に、対照の時間を対象の時間で割った。1 人比は同じ方式で 1 人 ÷ P 人、セル別比はセル別 ÷ 自動。1 を超えると対象が速い。倍率の中央値、四分位点と対の数は summary.csv にある。</p>
<p>全体は起動から終了までの RAW 単調時計。初期化、変換、最小出力、実行中の整合性確認を含む。RSS は Linux が報告した子孫のうち最大の単一プロセスのピークで、別実行の群 RSS は約 1 ms 間隔で子孫の VmRSS を合算した標本最大値。共有ページを重複して数え、短いピークや一部のプロセスを観測できない場合がある。最大観測プロセス数は samples.csv の observed_processes に記録した。処理時間、初期化時間、診断は分けて記録した。</p>
<p>H1 の競合入力では成功した反転数が異なり得る。H2 で初期達成または目標未達の場合は到達時間の比較から外した。グラフ内部では軌道を照合し、外部比較では同時に実行する独立軌道数をコア数に合わせた。外部の乱数列は実装ごとに異なる。適用外の説明と未完了点は samples.csv を参照。</p>
<p>遅延診断の校正・検査費は全体時間に含まれる。診断と逐次照合の時間は高速化の判定に使わない。適用できない欄は — または NA。</p>
<p>実装 <code>{escape(med["binding"]["revision"])}</code>　予定ハッシュ <code>{plan["checksum"]}</code></p>
<pre>python3 -B -m bench.applications.runner verify results/applications/{escape(med["run"])}/{target}
python3 -B -m bench.applications.runner summarize results/applications/{escape(med["run"])}/{target} --out NEW</pre>
</section></main><footer>EffectSTM　·　<a href="#top">先頭に戻る ↑</a></footer>
<script>const data={payload};{(BASE / "report.js").read_text()}</script></body></html>"""


def summarize(root: Path, out: Path):
    plan, rows = read(root)
    timings = plan["stage"] not in ("diagnostic", "verify", "memory")
    clocks = decode((root/"checks/clocks.json").read_text()) if plan["stage"] == "diagnostic" else None
    summary, points = aggregate(rows, clocks, timings)
    curves = []
    for row in rows:
        for result in row.get("results", []):
            for i, q in enumerate(result.get("quality", [])):
                curves.append(dict(id=row["id"], label=label(result), workers=result["workers"],
                                   method=result["method"], seed=result["seed"], sweep=i, **q))
    out.mkdir(parents=True, exist_ok=True)
    write_csv(out/"summary.csv", summary)
    write_csv(out/"samples.csv", points)
    if curves:
        write_csv(out/"quality.csv", curves)
    (out/"report.html").write_text(report(plan, rows, summary, points, curves))
    print(out, len(summary), "conditions", len(points), "samples")
