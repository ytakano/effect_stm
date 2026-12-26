"""Produce the Japanese overview from the verified HX90 measurements."""
import argparse
from collections import Counter, defaultdict
from csv import DictReader
from html import escape
from pathlib import Path
from tempfile import TemporaryDirectory

from .campaign import STAGES, compatible, directory
from .cdf import distributions, name
from .comparison import comparisons
from .records import BASE, decode, encode, file_hash, fixed, read, require, unseal
from .report import aggregate, write_csv
from .runner import ROOT
from .scaling import throughput, widths

DISTRIBUTION = ROOT/"g3-20261226/graph"
METRICS = {
    "wall_ms": ("全工程の実時間 (ms)", "起動直前から終了まで。小さいほど短い。"),
    "baseline_ratio": ("対照比 (倍)", "対照の時間 ÷ 対象の時間。1 を超えると対象が速い。"),
    "speedup_ratio": ("同じ方式の 1 人比 (倍)", "1 人の実時間 ÷ P 人の実時間。1 を超えると並列化で短縮。"),
    "cell_ratio": ("SS セル別 ÷ 自動 (倍)", "同じ人数で SS セル別と比較。1 を超えると自動が速い。"),
    "identity_ratio": ("SS 恒等表 ÷ 自動 (倍)", "同じ版管理実装の恒等表と比較。1 を超えると自動が速い。"),
    "no_stm_ratio": ("直接更新 ÷ SS 自動 (倍)", "同じ段階分けの非 STM 版と比較。1 を超えると自動が速い。"),
    "init_ms": ("初期化 (ms)", "内部版の初期化区間。全工程に含まれる。"),
    "process_ms": ("処理 (ms)", "H1 は更新。H2 は品質評価・候補探索・更新・出力変換。内部グラフは抽選・実行・順序ハッシュを含む。"),
    "rss_mib": ("最大の単一プロセス RSS (MiB)", "子孫のうち最大の単一プロセスの常駐量。"),
    "group_rss_mib": ("群 RSS の標本最大 (MiB)", "各子孫の VmRSS の合計。共有ページが重複し、短いピークを逃すことがある。"),
    "changes": ("変更数", "辺反転または実際に状態が変化した数。独立軌道は合計。"),
    "changes_s": ("変更 / 処理秒", "実際の変更数 ÷ 処理時間。"),
    "trajectories_s": ("完了軌道 / 秒", "同時起動した全軌道数 ÷ 全体の実時間。"),
    "requests_s": ("要求 / 処理秒", "拒否や無変更の候補も含む。"),
    "rejection_pct": ("拒否・無変更 (%)", "条件による拒否またはモデル上の無変更の割合。"),
    "conflicts": ("競合した試行数", "競合により確定しなかった STM 試行。"),
    "limit_runs": ("試行上限を含む実行数", "1 件以上上限に達した実行の総数。G2 はその軌道を中断する。"),
    "limit_requests": ("上限に達した要求の合計", "全反復で初回を含め 8 試行に達し失敗した要求の総数。中断分も含む。"),
    "observed_processes_min": ("最大観測プロセス数の最小値", "2 回のうち小さい方。KaSim では起動用プロセスも含む。"),
    "observed_processes_max": ("最大観測プロセス数の最大値", "2 回のうち大きい方。起動本数に届かない場合もある。"),
    "mean_width": ("平均段階幅", "1 軌道の候補数 ÷ 段階数。"),
    "groups": ("共有群数", "実効方式が自動のとき、推論された群の数。"),
    "group_words": ("共有語数", "版を共有する語の数。"),
    "p50_ns": ("要求 p50 (ns)", "校正済み TSC を使った別実行。"),
    "p99_ns": ("要求 p99 (ns)", "校正済み TSC を使った別実行。"),
    "success_p99_ns": ("成功時 p99 (ns)", "成功要求に限定した別実行。"),
    "observed_wall_ms": ("未達なども含む観測時間 (ms)", "初期達成、未達、試行上限も含む全観測値。到達時間の比較には使わない。"),
    "cpu_ms": ("合計 CPU 時間 (ms)", "全ワーカーを合計した CPU 時間。"),
    "plain_ratio": ("同方式の分割なし 1 人比 (倍)", "同じ更新方式で組を分割しない 1 人版（plain）の時間 ÷ 各構成の時間。"),
    "plain_seq_ratio": ("同じバッファの逐次 Rust 比 (倍)", "STM を使わず同じバッファで順に処理する 1 人版の時間 ÷ 各構成の時間。"),
    "g2_seq_ratio": ("元の逐次 Rust 比 (倍)", "追加実験で測り直した G2 逐次 Rust の時間 ÷ 各構成の時間。"),
    "components_ratio": ("成分分割 1 人比 (倍)", "同一の成分分割を含む 1 人版の時間 ÷ 各構成の時間。"),
    "busiest_pct": ("最多担当のワーカーの割合 (%)", "1 人に割り当てた最大候補数 ÷ 候補数。"),
    "total_ms": ("振り分けと実行 (ms)", "Issue #41 の計時区間。共通の入力作成と全照合は除く。"),
    "schedule_ms": ("振り分け (ms)", "全域の順番表や分類に費やした時間。"),
    "execute_ms": ("実行 (ms)", "境界の結合も含む。スレッド起動・終了、再投入を含む。"),
    "total_issue_ratio": ("#41 の逐次比 (倍)", "振り分けと実行の逐次時間中央値 ÷ 各方式の時間中央値。"),
    "wall_issue_ratio": ("#41 の全工程比 (倍)", "起動・入力生成・照合を含む逐次時間中央値 ÷ 各方式の時間中央値。"),
}
H1 = "H1　固定候補"
H2 = "H2　品質目標"
APP = "上流 remesh"
G2 = "G2　単一軌道"
ONE = "G3　1 軌道"
MANY = "G3　独立な複数軌道"
LINE = "追試　#41 固定結合"
FLOW = "追試　動的ポリマーの分担"
DESCRIPTIONS = {
    H1: "対照は同じ人数の fast-stm。上限を含む全件応答時も処理率を集計し、比は完全成功した対に限る。",
    H2: "対照は上流カーネル。各方式が同じ品質目標に達した対を比較する。",
    APP: "対照は上流アプリの元の処理。各方式 1 コアで同じメッシュを出力した。",
    G2: "対照は段階分けのない逐次 Rust。全方式が同じ候補列を使う。",
    ONE: "対照は逐次 Rust。同じモデル時刻までの 1 コアの実時間。",
    MANY: "対照は同じ本数を起動した逐次 Rust。数字は同時に走らせる軌道数。各軌道に 1 コアを割り当てる。",
    "遅延　H1": "H1 の内点をずらした 128² 格子。遅延は別実行の分位点の中央値。",
    "遅延　G2": "N=1,024。遅延は別実行の分位点の中央値。",
    "群 RSS　G3": "約 1 ms 間隔で標本を集めた別実行。数字は独立軌道の本数。",
    LINE: "400 万要求、各 5 シード。数字はワーカー数。使用範囲が狭くても初期化と照合は 100 万セル。倍率は中央値同士の比。",
    FLOW: "数字は全コア数。役割分担では抽選と順序記録に 1 人ずつ置き、更新は 1 人。役割＋分割では残りの全員で更新を分ける。",
}


def condition(d):
    if d["case"] == "remesh":
        return "shape.vtk · 2 周"
    if d["case"] in ("h1", "h2"):
        shape = {"regular":"規則", "jitter":"内点変位", "irregular":"不規則"}[d["shape"]]
        dist = {"uniform":"一様", "hot":"中央集中", "disjoint":"非重複", "adaptive":"品質目標"}[d["distribution"]]
        return f'{d["size"]}² · {shape} ({d["shape"]}) · {dist}'
    title = name(d["case"], d["size"], d["shape"])
    if d["case"] == "social":
        title += f' · p={d["prob"]/2:g} · '+("離散" if d["clock"] == "discrete" else "連続")
    return title


def category(stage, target, d):
    if stage == "diagnostic":
        return "遅延　H1" if target == "honeycomb" else "遅延　G2"
    if stage == "memory":
        return "群 RSS　G3"
    return {"honeycomb":H1 if d["case"]=="h1" else H2, "remesh":APP, "graph":G2,
            "external":ONE if d["copies"]==1 else MANY}[target]


def explorer(sets, line=(), flow=()):
    series = {k:{} for k in (H2, APP, H1, G2, ONE, MANY, "遅延　H1", "遅延　G2", "群 RSS　G3")}
    for (stage, target), summary in sets.items():
        if stage not in ("diagnostic","memory","full"):
            continue
        for d in summary:
            cat = category(stage, target, d)
            keys = ["method","workers","copies","ok","planned","reasons"]
            if stage == "diagnostic":
                selected = ("p50_ns","p99_ns","success_p99_ns","limit_requests","limit_runs","conflicts")
            elif stage == "memory":
                selected = ("group_rss_mib","observed_processes_min","observed_processes_max")
            else:
                selected = METRICS
            for key in selected:
                if key == "trajectories_s" and target != "external":
                    continue
                if d.get(key) is not None:
                    keys.append(key)
                    if key.endswith("_ratio"):
                        keys.extend(key[:-5]+suffix for suffix in ("pairs","q1","q3"))
            series[cat].setdefault(condition(d), []).append({k:d[k] for k in keys})
    for d in line:
        version = {"original32":"元の 32 bit","current32":"現行 32 bit","current64":"現行 64 bit"}[d["version"]]
        key = f'{d["sites"]:,} セル · {version}'
        row = dict(method=d["mode"], workers=d["threads"], copies=1, ok=5, planned=5, reasons="ok",
                   cpu_ms=d["cpu_us"]/1000, rss_mib=d["rss_kib"]/1024, conflicts=d["conflicts"])
        for k in ("total","wall","schedule","execute"):
            row[k+"_ms"] = d[k+"_ns"]/1e6
        for k in ("total","wall"):
            row[k+"_issue_ratio"] = d[k+"_issue_ratio"]
        series.setdefault(LINE,{}).setdefault(key,[]).append(row)
    for d in flow:
        method = {"seq":"Rust", "ss-auto":"SS 自動", "ss-cell":"SS セル別"}[d["method"]]
        key = name(d["case"],d["size"],d["shape"])+" · "+method
        row = dict(method=d["mode"], copies=1, workers=d["workers"], ok=d["pairs"], planned=d["pairs"],
                   reasons="ok", busiest_pct=100*d["busiest"])
        for k in ("cpu_ms","rss_mib","wall_ms"):
            row[k] = d[k]
        for k in ("plain","plain_seq","g2_seq","components","cell"):
            if k+"_ratio" in d:
                row[k+"_pairs"] = d["pairs"]
                for suffix in ("_q1","_q3","_ratio"):
                    row[k+suffix] = d[k+suffix]
        series.setdefault(FLOW,{}).setdefault(key,[]).append(row)
    for scope, modes in [(LINE, ("serial","global","static","aligned","distributed")),
                         (FLOW, ("g2","plain","draw","trace","pipe","components","mixed"))]:
        for rows in series.get(scope,{}).values():
            rows.sort(key=lambda row: (modes.index(row["method"]),row["workers"]))
    series = {k:v for k,v in series.items() if v}
    return dict(series=series, metrics=METRICS, descriptions=DESCRIPTIONS)


def script(payload):
    return encode(payload).replace("<","\\u003c")


def table(headers, rows):
    head = "".join("<th>"+escape(text)+"</th>" for text in headers)
    body = []
    for row in rows:
        require(len(row) == len(headers), "table width")
        cells = "".join("<td>"+escape(str(value))+"</td>" for value in row)
        body.append("<tr>"+cells+"</tr>")
    return '<div class="scroll"><table><thead><tr>'+head+'</tr></thead><tbody>'+"".join(body)+'</tbody></table></div>'


def supplemental(prefix, meta):
    from . import locality, overhead, pipeline
    from .cppc import performance
    line = directory(prefix,"issue41")/"line"
    header, _ = locality.read_plan(line)
    require(header["environment"]==meta["environment"] and
            header["binding"]["revision"]==meta["binding"]["revision"], "issue #41 environment")
    with (line/"checks/schedule.csv").open() as fp:
        original = list(DictReader(fp))
    results = locality.read(line)
    extras = dict(line=locality.summary(results), original=original, line_trials=len(results))
    root = directory(prefix,"flow")
    for stage in pipeline.STAGES:
        plan, points = pipeline.read(root/stage,stage)
        require(plan["environment"]==meta["environment"] and
                {k:v for k,v in plan["binding"].items() if k!="flow"}==meta["binding"], "flow environment")
        if stage=="full":
            extras.update(flow=pipeline.summary(points,stage), flow_trials=len(points))
    for label, path in [("cppc", ROOT/(prefix+"-cppc.json")), ("frequency", ROOT/(prefix+"-frequency.json")),
                        ("overhead", overhead.OUTPUT)]:
        d = unseal(decode(path.read_text()))
        require(fixed(d["before"])==fixed(d["after"])==meta["environment"], "unrelated load check")
        if label!="overhead":
            require(d["binding"]==meta["binding"], "wrong load check")
        if label=="cppc":
            for experiment in d["loads"]:
                for row in experiment["rows"]:
                    require(row["estimate"]==[performance(a,b) for a,b in
                            zip(row["before"],row["after"],strict=True)], "CPPC drift")
        extras[label]=d
    return extras


def mesh_outcomes(rows):
    hashes = defaultdict(set)
    irregular = []
    for row in rows:
        d = row["results"][0]
        if d["case"]!="h2":
            continue
        hashes[d["shape"],d["size"],d["seed"]].add(d["state_hash"])
        if d["shape"]=="irregular" and d["workers"]==7 and d["method"]=="ss-auto":
            start, end = d["quality"][0],d["quality"][-1]
            irregular.append(dict(fraction=end["excess"]/start["excess"], **end))
    require(all(len(v)==1 for (shape,_,_),v in hashes.items() if shape!="irregular"),
            "different quality histories need separate discussion")
    return dict(irregular=irregular, variants=[len(v) for (shape,_,_),v in hashes.items() if shape=="irregular"])


def data(prefix, out):
    plans, sets, points, stats, ledger, pair_rows = {}, {}, {}, {}, [], []
    ticks, samples, temperatures = [], {}, []
    for stage, targets in STAGES.items():
        for target in targets:
            root = directory(prefix,stage)/target
            plan, rows = read(root)
            require((plan["target"],plan["stage"],plan["metadata"]["run"]) ==
                    (target,stage,root.parent.name), "unexpected trial")
            plans[stage,target] = plan
            stats[stage,target] = Counter(r["status"] for r in rows)
            ledger.append(dict(stage=stage,target=target,planned=plan["count"],recorded=len(rows),
                               status=encode(dict(stats[stage,target])),plan=plan["checksum"],
                               runs=file_hash(root/"runs.jsonl"), final=file_hash(root/"checks/final.json"),
                               summary=file_hash(root/"summary.csv"),report=file_hash(root/"report.html")))
            if stage not in ("full","memory","diagnostic","batch"):
                continue
            clocks = decode((root/"checks/clocks.json").read_text()) if stage == "diagnostic" else None
            if stage == "diagnostic":
                require(len(clocks)==len(rows) and not any("error" in d for d in clocks.values()),
                        "clock rejection requires separate counts")
                samples[target]=sum(v["samples"] for v in clocks.values())
                ticks.extend(w["calibration"]["hz"] for row in rows for w in row["results"][0]["clocks"])
            if stage == "full":
                for path in sorted((root/"checks").glob("before-*.json")):
                    before, after = [decode(x.read_text()) for x in
                                     (path, path.with_name(path.name.replace("before-","after-")))]
                    require(before["swap_pages"]==after["swap_pages"], "swap during full trial")
                    temperatures.extend(int(d["tctl_millidegrees_c"])/1000 for d in (before,after))
                if target == "honeycomb":
                    quality = mesh_outcomes(rows)
            summary, sample = aggregate(rows, clocks, stage in ("full","batch"))
            sets[stage,target] = summary
            if stage in ("full","memory"):
                points[stage,target] = sample
                pair_rows.extend(dict(stage=stage,target=target,**entry)
                                 for entry in comparisons(sample,resources_only=stage=="memory"))
            if stage == "full" and target == "graph":
                parallel = widths(rows)
    meta = plans["full","graph"]["metadata"]
    for (stage, target), plan in plans.items():
        require(plan["metadata"]["environment"] == meta["environment"] and
                plan["metadata"]["binding"]["revision"] == meta["binding"]["revision"]
                and not plan["metadata"]["binding"]["changes"], "mixed environment or revision")
        if stage == "smoke":
            require(plan["metadata"]["binding"] == plans["full",target]["metadata"]["binding"],
                    "wrong smoke binary")
        else:
            compatible(plan, plans["full",target],stage)
    g3 = plans["full","external"]["metadata"]
    require(g3["eligibility"] == file_hash(DISTRIBUTION/"eligibility.json") and
            g3["replay"] == file_hash(DISTRIBUTION/"checks/replay.json"), "wrong G3 evidence")
    write_csv(out/"runs.csv", ledger)
    write_csv(out/"comparisons.csv", pair_rows)
    rates = throughput(points["full","external"])
    write_csv(out/"widths.csv", parallel)
    write_csv(out/"throughput.csv", rates)
    summary = distributions(DISTRIBUTION, out)
    batch = unseal(decode((directory(prefix,"batch")/"choice.json").read_text()))
    require(batch["batch"] == plans["full","graph"]["batch"] and
            batch["manifest"] == plans["batch","graph"]["checksum"], "wrong batch")
    return dict(sets=sets, points=points, plans=plans, ledger=ledger, stats=stats, pairs=pair_rows,
                batch=batch, cdf=summary, prefix=prefix, widths=parallel, throughput=rates,
                ticks=ticks, samples=samples, temperatures=temperatures, quality=quality,
                **supplemental(prefix, meta))


def input_checksums(prefix):
    """Bind the fixed narrative to the measured data and local drill-down tables."""
    paths = [ROOT/(prefix+"-frequency.json"), ROOT/(prefix+"-cppc.json"),
             ROOT/"validation/clock-overhead.json", ROOT/"validation/first-event.json",
             ROOT/"audit-02/remesh/anchors.log", DISTRIBUTION/"checks/replay.json",
             DISTRIBUTION/"checks/rates.json", directory(prefix,"batch")/"choice.json",
             directory(prefix,"pilot")/"budget.json"]
    stages = {**STAGES, "flow":("verify","pilot","full"), "issue41":("line",)}
    for stage, targets in stages.items():
        for target in targets:
            folder = directory(prefix,stage)/target
            paths.extend(folder/name for name in ("checks/final.json","summary.csv","samples.csv","report.html"))
    paths.append(directory(prefix,"full")/"honeycomb/quality.csv")
    return "".join(file_hash(p)+"  "+str(p)+"\n" for p in sorted(paths))


def build(prefix, out):
    from .findings import sections
    require(input_checksums(prefix)==(BASE/"hx90-app-02.sha256").read_text(),
            "the published interpretation refers to different measurements")
    contents = data(prefix, out)
    cdf = contents["cdf"]
    fragments = sections(contents)
    fragments.update(STYLE=(BASE/"style.css").read_text(),
                     EXPLORER=(BASE/"explorer.js").read_text(),
                     GRAPH=(BASE/"cdf.js").read_text(), PREFIX=prefix,
                     TRIALS=script(explorer(contents["sets"],contents["line"],contents["flow"])),
                     CURVES=script({k:cdf[k] for k in ("chart","metrics")}))
    html = (BASE/"overview.html.in").read_text()
    for key, value in fragments.items():
        require("@"+key+"@" in html, "unknown template key "+key)
        html = html.replace("@"+key+"@", str(value))
    require(all("@"+k+"@" not in html for k in fragments), "unresolved report template")
    return html


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prefix", default="hx90-app-02")
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    target = Path("docs/application_results.html")
    output = directory(args.prefix, "summary")
    with TemporaryDirectory() as temp:
        tmp = Path(temp)
        html = build(args.prefix, tmp).encode()
        if args.verify:
            require(target.read_bytes()==html, "HTML differs")
            for p in tmp.iterdir():
                require(p.read_bytes()==(output/p.name).read_bytes(), p.name+" differs")
        else:
            output.mkdir(parents=True, exist_ok=True)
            for p in tmp.iterdir():
                (output/p.name).write_bytes(p.read_bytes())
            target.write_bytes(html)
        print("verified" if args.verify else "wrote",target,output)


if __name__ == "__main__":
    main()
