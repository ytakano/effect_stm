"""Independent follow-up comparing G2 with other ways to split a single polymer simulation."""
import argparse
from collections import defaultdict
import fcntl
from pathlib import Path
import subprocess
import tempfile
import time

from .matrix import CPUS, LIMITS, SEEDS, graphs
from .records import (BASE, METER, check_row, decode, encode, environments, file_hash,
                      fixed, require, seal, unseal)
from .report import point, stats, write_csv
from .runner import ROOT, argv, binding, environment, save, source, stop

PROGRAM = Path("target/application-flow/release/polymer-flow")
RUN = ROOT/"hx90-app-02-flow"
STAGES = ("verify", "pilot", "full")
SS = ("ss-auto", "ss-cell")
VARIANTS = (
    [("seq", "g2", 1)] +
    [(m, "g2", n) for m in SS for n in (1, 7)] +
    [(m, k, n) for m in ("seq", *SS)
     for k, n in (("plain", 1), ("trace", 2), ("draw", 2), ("pipe", 3))] +
    [(m, k, n) for m in SS for k in ("components", "mixed")
     for n in ((1, 3, 5, 7) if k == "components" else (3, 5, 7))]
)


def jobs(stage):
    """Pairs of opposite order, with deterministic rotation between pairs and inputs."""
    require(stage in STAGES, "unknown follow-up stage")
    result = []
    inputs = [s for s in graphs(stage, 1024) if s["case"] != "social"]
    for i, spec in enumerate(inputs):
        for rep, seed in enumerate(SEEDS[stage]):
            start = (i+rep//2) % len(VARIANTS)
            options = VARIANTS[start:] + VARIANTS[:start]
            if rep % 2:
                options.reverse()
            for method, mode, workers in options:
                program = dict(spec, initial_seed=(17, 23)[rep] if stage=="pilot" else 42,
                               seed=seed, method=method, workers=workers, cpus=CPUS[:workers])
                if mode != "g2":
                    program["mode"] = mode
                result.append(dict(index=i, rep=rep, copies=1, spec=program))
    return result


def binaries():
    result = binding("graph")
    require(not result["changes"],"the original graph program changed")
    parent = BASE/"flow"
    files = [PROGRAM, BASE/"pipeline.py", BASE/"flow-audit.sh", parent/"Cargo.toml", parent/"Cargo.lock",
             *sorted((parent/"src").rglob("*.rs"))]
    if (parent/"build.rs").exists():
        files.append(parent/"build.rs")
    result["flow"] = {str(p):file_hash(p) for p in files}
    return result


def plan_run(root, stage):
    schedule = jobs(stage)
    env, code = fixed(environment()), binaries()
    earlier = {}
    for prev in STAGES[:STAGES.index(stage)]:
        folder = root.parent/prev
        old, values = read(folder, prev)
        require(old["environment"]==env and old["binding"]==code and
                all(v["status"]=="ok" for v in values), "incompatible precursor")
        earlier[prev] = file_hash(folder/"checks/final.json")
    plan = seal(dict(count=len(schedule), target="graph", stage=stage, jobs=schedule,
                     binding=code, environment=env, earlier=earlier, limits=LIMITS,
                     timer="CLOCK_MONOTONIC_RAW/hpet", batch=1024, unit="one trajectory"))
    root.mkdir(parents=True)
    (root/"checks").mkdir()
    save(root/"manifest.json",plan)
    print(stage, plan["count"], plan["checksum"],flush=True)


def read_plan(root, stage):
    plan = decode((root/"manifest.json").read_text())
    unseal(plan)
    require(plan["stage"]==stage and plan["target"]=="graph" and plan["jobs"]==jobs(stage)
            and plan["count"]==len(plan["jobs"]) and plan["limits"]==LIMITS and plan["batch"]==1024,
            "wrong flow plan")
    require(set(plan["earlier"])==set(STAGES[:STAGES.index(stage)]), "missing precursor")
    for prev, sha in plan["earlier"].items():
        folder = root.parent/prev
        require(file_hash(folder/"checks/final.json")==sha, "changed precursor")
        earlier, _ = read(folder,prev)
        require(earlier["environment"]==plan["environment"] and earlier["binding"]==plan["binding"],
                "precursor environment or executable changed")
    return plan


def measure(plan, i):
    job = plan["jobs"][i]
    spec = job["spec"]
    args = argv(spec, plan["stage"])
    if "mode" in spec:
        args[0] = str(PROGRAM)
    row = dict(job=job, id=f'{plan["checksum"]}:{i}', source=[source()])
    require(row["source"]==["hpet"], "clocksource before trial")
    with tempfile.TemporaryDirectory(dir="target") as tmp:
        output = Path(tmp)/"result.json"
        params = encode(dict(commands=[dict(args=args, out=str(output), cpus=spec["cpus"])],
                             limit=plan["limits"]["address_space_mib"]<<20))
        begin = time.monotonic()
        proc = subprocess.Popen([METER], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True, start_new_session=True)
        try:
            out, err = proc.communicate(params, timeout=plan["limits"]["seconds"])
        except BaseException as exc:
            stop(proc)
            if not isinstance(exc,subprocess.TimeoutExpired):
                raise
            row.update(status="timeout", elapsed_s=time.monotonic()-begin)
        else:
            raw = output.read_text() if output.exists() else ""
            try:
                result = decode(raw)
                require(proc.returncode==0 and not err, "child error")
                row.update(metrics=decode(out), results=[result], status=result["status"])
            except (ValueError, KeyError, TypeError) as exc:
                row.update(status="invalid", supervisor=out, stderr=err, stdout=raw, error=str(exc))
        row["source"].append(source())
    return row


def validate(plan, i, row, seen):
    job = plan["jobs"][i]
    group = seen.setdefault((job["index"],job["rep"]), {})
    check_row(plan, i, row, group)
    require(row["status"]=="ok", "incomplete trajectory, stop the follow-up")
    d = row["results"][0]
    spec = job["spec"]
    mode = spec.get("mode")
    require(d.get("mode")==mode and d["conflicts"]==0 and d["attempts"]==d["requests"]
            and d["requests"]>0 and d["retry_limits"]==0, "unexpected execution mode or retry")
    for k in ("outcomes","initial","final"):
        require(group.setdefault(k,d[k])==d[k], "different "+k)
    if mode is None:
        return
    start = int(mode in ("draw","pipe","mixed"))
    end = spec["workers"]-int(mode in ("trace","pipe","mixed"))
    require(sum(d["worker_commits"][start:end])==d["requests"],"work credited to helper")
    full, extra = divmod(d["requests"],spec["batch"])
    chunks = {str(spec["batch"]):full} if full else {}
    if extra:
        chunks[str(extra)]=1
    require(d["width_unit"]=="chunk" and d["width_histogram"]==chunks
            and d["stages"]==d["batches"]==full+bool(extra),
            "chunk accounting")
    if mode in ("components","mixed"):
        require(d["batches"]<=d["component_count"]<=d["requests"]
                and 0<d["max_component"]<=spec["batch"], "component accounting")
        for k in ("component_count","max_component"):
            require(group.setdefault(k,d[k])==d[k], "non-reproducible "+k)


def collect(root, stage):
    plan = read_plan(root,stage)
    env = environment()
    require(binaries()==plan["binding"] and fixed(env)==plan["environment"], "implementation or host drift")
    checks = root/"checks"
    save(checks/"before-1.json",env)
    groups = {}
    try:
        with (root/"runs.jsonl").open("x") as log:
            for i in range(plan["count"]):
                row = measure(plan,i)
                print(encode(seal(row)),file=log,flush=True)
                try:
                    validate(plan,i,row,groups)
                except Exception:
                    save(checks/f"counterexample-{i}.json",row)
                    raise
                if (i+1)%len(VARIANTS)==0:
                    print(stage, i+1, plan["count"],flush=True)
    finally:
        after = environment()
        save(checks/"after-1.json",after)
    require(binaries()==plan["binding"] and fixed(after)==plan["environment"], "post-run drift")
    save(checks/"final.json",seal(dict(manifest=plan["checksum"],runs=file_hash(root/"runs.jsonl"),
                                     checks={p.name:file_hash(p) for p in checks.iterdir()})))


def read(root, stage):
    plan = read_plan(root,stage)
    checks = root/"checks"
    final = unseal(decode((checks/"final.json").read_text()))
    require(final["manifest"]==plan["checksum"] and final["runs"]==file_hash(root/"runs.jsonl"),
            "mismatched flow evidence")
    for name, sha in final["checks"].items():
        require(Path(name).name==name and file_hash(checks/name)==sha, "modified evidence")
    environments(checks, final["checks"], plan["environment"])
    groups, samples = {}, []
    with (root/"runs.jsonl").open() as fp:
        for i,line in enumerate(fp):
            require(i<plan["count"] and line.endswith("\n"), "truncated or extra trial")
            row = unseal(decode(line))
            validate(plan,i,row,groups)
            p = point(row, None)
            d = row["results"][0]
            p.update(mode=d.get("mode","g2"), component_count=d.get("component_count"),
                     max_component=d.get("max_component"), trace_hash=d["trace_hash"],
                     state_hash=d["state_hash"], busiest=max(d["worker_commits"])/d["requests"])
            p["width_unit"] = d.get("width_unit", "stage" if d["stages"] else None)
            p["mean_chunk_size"] = d["requests"]/d["batches"] if d["batches"] else None
            if p["width_unit"]=="chunk":
                p.update(stages=None, mean_width=None)
            samples.append(p)
    require(len(samples)==plan["count"], "missing flow results")
    return plan, samples


def summary(samples, stage):
    keyed = defaultdict(dict)
    axes = ("case","size","shape","method","mode","workers")
    for p in samples:
        batch = keyed[tuple(p[k] for k in axes)]
        require(p["seed"] not in batch, "duplicate sample")
        batch[p["seed"]] = p
    records = []
    for key, group in sorted(keyed.items()):
        case, n, shape, method, mode, cores = key
        require(set(group)==set(SEEDS[stage]), "missing seed")
        entry = dict(zip(axes,key,strict=True), pairs=len(group))
        entry["width_unit"] = next(iter(group.values()))["width_unit"]
        for field in ("wall_ms","cpu_ms","init_ms","process_ms","rss_mib","requests","changes",
                      "batches","stages","mean_width","mean_chunk_size","component_count",
                      "max_component","busiest","conflicts",
                      "groups","group_words"):
            entry[field] = stats(p[field] for p in group.values())[0]
        controls = dict(plain=(method, "plain", 1), g2_seq=("seq","g2",1),
                        g2=(method,"g2",1), plain_seq=("seq","plain",1))
        if mode in ("components","mixed"):
            controls["components"] = (method,"components",1)
            if mode=="mixed":
                controls["same_updaters"] = (method,"components",cores-2)
                controls["mixed"] = (method,"mixed",3)
        if method=="ss-auto":
            controls["cell"] = ("ss-cell",mode,cores)
        if stage!="verify":
            for label, control in controls.items():
                base = keyed.get((case,n,shape,*control))
                require(base and group.keys()==base.keys(), "unpaired control")
                ratios = [base[seed]["wall_ms"]/p["wall_ms"] for seed,p in group.items()]
                entry[label+"_ratio"], entry[label+"_q1"], entry[label+"_q3"] = stats(ratios)
        records.append(entry)
    return records


def summarize(root, stage, out):
    from .overview import table
    plan, points = read(root,stage)
    values = summary(points,stage)
    write_csv(out/"summary.csv",values)
    write_csv(out/"samples.csv",points)
    title = {"verify":"全候補の照合","pilot":"予備 2 回","full":"6 回の実測"}[stage]
    def value(d, key, decimals=3):
        x = d.get(key)
        return "—" if x is None else f"{x:,.{decimals}f}"
    groups = defaultdict(list)
    for d in values:
        groups[d["case"],d["shape"],d["size"]].append([
            d["method"],d["mode"],d["workers"],d["pairs"],
            value(d,"wall_ms"), value(d,"cpu_ms"), value(d,"rss_mib",2),
            value(d,"plain_ratio"),value(d,"g2_ratio"),value(d,"g2_seq_ratio"),
            value(d,"components_ratio"),value(d,"mixed_ratio"),value(d,"cell_ratio"),
            value(d,"component_count",0),value(d,"max_component",0)])
    labels = ["方式","役割","CPU","反復","全工程 ms","CPU ms","RSS MiB","plain 比","元の 1 人比",
              "元の逐次比","成分 1 人比","mixed 3 人比","セル別比","成分総数","最大成分の件数"]
    parts = []
    for (case,shape,size), rows in groups.items():
        name = "直鎖" if case=="chain" else "分岐"
        roots = 1 if shape=="one" else size//16
        parts.append(f'<details><summary>{name}　{size:,} ユニット　根 {roots:,} 個</summary>'+
                     table(labels,rows)+'</details>')
    html = f"""<!doctype html><html lang="ja"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1"><title>ポリマーの追加実験　{title}</title>
<style>{(BASE/"style.css").read_text()}header>div{{display:block}}td{{white-space:nowrap}}</style></head>
<body><header><div><span class="kicker">EFFECTSTM　/　単一軌道の追加実験</span>
<h1>動的ポリマーの役割分担と更新順</h1><p>{title}　·　{plan["count"]:,} 件　·　1 軌道に 1〜7 コア</p></div></header>
<main><section><a href="summary.csv">集計</a>　<a href="samples.csv">全点</a>　<a href="manifest.json">予定表</a>
<p>上限 1,024 件で候補を扱う。G2 と同じモデル、時刻、乱数、SS 取引、全候補の記録と終了条件を使い、同じ seed の全方式で逐次版の記録と最終状態に一致することを確認した。全工程に抽選と順序ハッシュを含める。</p>
<ul><li>g2 は元の段階分けを使うプログラム。seq だけは段階分けを行わない。</li>
<li>plain は 1 人ですべてを処理する。draw は抽選、trace は順序ハッシュ、pipe はその両方に各 1 人を割り当て、更新を 1 人が担う。</li>
<li>components は各組で同じユニットに触れ得る操作を連結成分にまとめ、同じ成分を 1 人が候補順に実行する。
mixed はさらに抽選と順序ハッシュに各 1 人を割り当てる。表の CPU は専任者を含む。</li></ul>
<p>各時間と RSS は中央値。倍率は見出しの対照時間 ÷ 各行の時間を seed ごとに計算した中央値。
plain・元の 1 人・成分 1 人・mixed 3 人の対照は同じ方式。元の逐次は g2 の seq、セル別は同じ役割と人数の ss-cell。
照合実行の倍率は算出しない。各対照の四分位点は集計 CSV にある。</p>
{''.join(parts)}</section></main></body></html>"""
    (out/"report.html").write_text(html)
    print(stage, len(points), "verified,", len(values), "conditions,",round(sum(p["wall_ms"] for p in points)/1000,2),"s")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage",choices=STAGES)
    parser.add_argument("action",choices=("plan","run","replay","summarize"))
    parser.add_argument("--root",type=Path,default=RUN)
    args = parser.parse_args()
    stage = args.stage
    root = args.root/stage
    if args.action=="plan":
        plan_run(root, stage)
    elif args.action=="run":
        with (ROOT/".measurement.lock").open("a") as lock:
            fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
            collect(root,stage)
        summarize(root,stage,root)
    elif args.action=="summarize":
        summarize(root,stage,root)
    else:
        with tempfile.TemporaryDirectory() as tmp:
            summarize(root,stage,Path(tmp))
            for p in Path(tmp).iterdir():
                require(p.read_bytes()==(root/p.name).read_bytes(), p.name+" differs")


if __name__=="__main__":
    main()
