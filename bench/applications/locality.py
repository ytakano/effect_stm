"""HX90 follow-up to the final scheduling experiment in GitHub issue #41."""
import argparse
from collections import defaultdict
import csv
import fcntl
from pathlib import Path
import random
import subprocess
import tempfile

from .matrix import CPUS, LIMITS
from .records import BASE, METER, decode, encode, environments, file_hash, fixed, require, seal, unseal
from .report import stats, write_csv
from .runner import ROOT, capture, environment, save, stop

COMMIT = "d480dfbefe2ba1d81b0a138cb2fe7816f5c7c545"
BUILD = Path("target/application-issue41")
SOURCE = BUILD/"src/crates/effect-stm/examples/polymer_schedule.rs"
REFERENCE = BUILD/"src/bench/polymer/results/schedule.csv"
RUN = ROOT/"hx90-app-02-issue41"/"line"
VERSIONS = ("original32","current32","current64")
MODES = ("global","static","aligned","distributed")
SITES = (65536,1000000)
WORKERS = (1,2,3,4,5,7)
FIELDS = "sites threads seed mode requests formed broken conflicts resubmits schedule_ns execute_ns total_ns".split()
REFERENCE_SHA = "2fa8220c047fa4a20dd50b875e336e299dce835c86d1b573c63bfee13e820968"
SOURCE_SHA = "6b30827a131bb2475497f5a05d05af2f0c625b1e7e5f0710552139af6c945705"


def jobs():
    result = []
    cases = [("serial",1)] + [(m,n) for n in WORKERS for m in MODES]
    for seed in range(1,6):
        batch = [dict(version=v, mode=m, sites=size, threads=n, seed=seed, cpus=CPUS[:n])
                 for size in SITES for m,n in cases for v in VERSIONS]
        random.Random(seed).shuffle(batch)
        result.extend(batch)
    return result


def reference(source):
    require(file_hash(source)==REFERENCE_SHA,"unexpected original CSV")
    counts = {}
    observed = set()
    with source.open() as fp:
        for r in csv.DictReader(fp):
            n,seed = int(r["sites"]),int(r["seed"])
            key=(n,seed,r["mode"],int(r["threads"]))
            require(key not in observed, "duplicate reference run")
            observed.add(key)
            pair = int(r["formed"]),int(r["broken"])
            require(counts.setdefault((n,seed),pair)==pair and int(r["requests"])==4000000,
                    "reference counts")
    require(len(observed)==210 and len(counts)==10, "missing reference row")
    return counts


def parse(text):
    reader = csv.DictReader(text.splitlines())
    row, = reader
    require(reader.fieldnames == FIELDS and list(row)==FIELDS,"unexpected output")
    return {k:v if k=="mode" else int(v) for k,v in row.items()}


def check(plan, i, row, counts):
    job = plan["jobs"][i]
    require(row["job"]==job and row["id"]==f'{plan["checksum"]}:{i}', "wrong order or duplicate trial")
    require(row["status"]=="ok","incomplete cross-check")
    m = row["meter"]
    require(m["codes"]==[0] and m["end_raw_ns"]-m["start_raw_ns"]==m["wall_ns"]>0
            and m["rss_kib"]>0 and m["cpu_us"]>=0, "meter")
    d = parse(row["stdout"])
    for k in ("sites","threads","seed","mode"):
        require(job[k]==d[k], f"wrong {k}")
    require(d["requests"]==4000000 and (d["formed"],d["broken"])==counts[d["sites"],d["seed"]],
            "different proposal outcomes")
    require(0 <= d["schedule_ns"] and d["execute_ns"]>0 and
            d["total_ns"]==d["schedule_ns"]+d["execute_ns"]<=m["wall_ns"],"bad timing")
    require(0<=d["resubmits"]<=1024*d["requests"] and
            0<=d["conflicts"]-3*d["resubmits"]<=2*d["requests"] and
            (d["threads"]!=1 or not d["conflicts"]),"bad attempt counts")
    return dict(id=row["id"], version=job["version"], **d, wall_ns=m["wall_ns"],
                cpu_us=m["cpu_us"],rss_kib=m["rss_kib"])


def binding():
    require(file_hash(SOURCE)==SOURCE_SHA,"wrong schedule source")
    inputs = [METER,SOURCE,REFERENCE,BASE/"locality.py",BASE/"records.py",BASE/"runner.py",
              BASE/"matrix.py",*sorted(p for p in (BASE/"issue41").rglob("*")
                                       if p.is_file() and p.suffix not in (".md",".pyc")),
              *(BUILD/v for v in VERSIONS)]
    for variant in VERSIONS:
        folder = BUILD/"generated"/variant
        require(file_hash(BUILD/variant) == file_hash(folder/"target/release/polymer_schedule"),
                f"wrong binary for {variant}")
        inputs.extend(folder/f for f in ("Cargo.lock", "Cargo.toml", "src/main.rs", "features.txt", "runtime.txt"))
    for root in (BUILD/"src", Path(".")):
        inputs.append(root/"Cargo.toml")
        for crate in ("effect-stm", "stm", "stm-spi", "stm-backends", "stm-macros", "stm-compiler", "stm-ir"):
            folder = root/"crates"/crate
            inputs.append(folder/"Cargo.toml")
            inputs.extend(sorted((folder/"src").rglob("*.rs")))
    inputs += [Path("bench/hx90.py"),Path("bench/hx90_snapshot.py")]
    return dict(hashes={str(p):file_hash(p) for p in inputs}, revision=capture("git","rev-parse","HEAD"),
                rustc=capture("rustc","+stable","-Vv"), source=COMMIT)


def plan_run(root):
    expected = reference(REFERENCE)
    require(len(expected)==10,"missing reference data")
    table=jobs()
    plan=seal(dict(jobs=table,count=len(table),binding=binding(),environment=fixed(environment()),
                   method="SS-STM per-cell, 3 attempts, at most 1024 resubmits per request",
                   timer="Instant / total_ns vs CLOCK_MONOTONIC_RAW / wall_ns",limits=LIMITS))
    root.mkdir(parents=True)
    (root/"checks").mkdir()
    (root/"checks/schedule.csv").write_bytes(REFERENCE.read_bytes())
    save(root/"manifest.json",plan)
    print(root,plan["count"],plan["checksum"])


def read_plan(root):
    plan=decode((root/"manifest.json").read_text())
    unseal(plan)
    require(plan["binding"]["source"]==COMMIT and plan["jobs"]==jobs() and plan["count"]==len(plan["jobs"])
            and plan["limits"]==LIMITS,"wrong issue #41 plan")
    return plan,reference(root/"checks/schedule.csv")


def measure(plan,i):
    j=plan["jobs"][i]
    row=dict(job=j,id=f'{plan["checksum"]}:{i}')
    with tempfile.TemporaryDirectory(dir="target") as tmp:
        output=Path(tmp)/"result.csv"
        args=[str(BUILD/j["version"]),*(str(j[k]) for k in ("sites","threads","seed","mode"))]
        params=encode(dict(commands=[dict(args=args,out=str(output),cpus=j["cpus"])],
                           limit=plan["limits"]["address_space_mib"]<<20))
        proc=subprocess.Popen([METER],stdin=subprocess.PIPE,stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE,text=True,start_new_session=True)
        try:
            stdout,stderr=proc.communicate(params,timeout=plan["limits"]["seconds"])
        except subprocess.TimeoutExpired:
            stop(proc)
            return dict(row,status="timeout")
        except BaseException:
            stop(proc)
            raise
        row.update(stdout=output.read_text() if output.exists() else "", stderr=stderr,
                   meter=decode(stdout) if proc.returncode==0 else stdout,
                   status="ok" if proc.returncode==0 and not stderr else "failed")
    return row


def collect(root):
    plan,counts=read_plan(root)
    require(binding()==plan["binding"],"implementation changed")
    require(not (root/"runs.jsonl").exists(),"use a new directory for an interrupted campaign")
    checks=root/"checks"
    env=environment()
    require(fixed(env)==plan["environment"],"stale environment")
    save(checks/"before-1.json",env)
    try:
        with (root/"runs.jsonl").open("x") as log:
            for i in range(plan["count"]):
                row=measure(plan,i)
                print(encode(seal(row)),file=log,flush=True)
                try:
                    check(plan,i,row,counts)
                except Exception:
                    save(checks/f"counterexample-{i}.json",row)
                    raise
                if (i+1)%50==0:
                    print(root,i+1,plan["count"],flush=True)
    finally:
        after=environment()
        save(checks/"after-1.json",after)
    require(fixed(after)==plan["environment"] and binding()==plan["binding"],"drift")
    save(checks/"final.json",seal(dict(manifest=plan["checksum"],runs=file_hash(root/"runs.jsonl"),
                                     checks={p.name:file_hash(p) for p in checks.iterdir()})))


def read(root):
    plan,counts=read_plan(root)
    final=unseal(decode((root/"checks/final.json").read_text()))
    require(final["manifest"]==plan["checksum"] and final["runs"]==file_hash(root/"runs.jsonl"),
            "mismatched issue #41 evidence")
    for name,sha in final["checks"].items():
        require(Path(name).name==name and file_hash(root/"checks"/name)==sha,"modified evidence")
    environments(root/"checks",final["checks"],plan["environment"])
    data=[]
    with (root/"runs.jsonl").open() as fp:
        for i,line in enumerate(fp):
            require(i<plan["count"] and line.endswith("\n"),"extra or truncated trial")
            data.append(check(plan,i,unseal(decode(line)),counts))
    require(len(data)==plan["count"],"missing issue #41 runs")
    return data


def summary(data):
    grouped=defaultdict(dict)
    for d in data:
        key=d["version"],d["sites"],d["mode"],d["threads"]
        require(d["seed"] not in grouped[key],"duplicate run")
        grouped[key][d["seed"]]=d
    result=[]
    for (version,n,mode,p),batch in sorted(grouped.items()):
        serial=grouped[version,n,"serial",1]
        require(set(batch)==set(serial)==set(range(1,6)),"missing seed")
        record=dict(version=version,sites=n,mode=mode,threads=p,seeds=5)
        for key in ("schedule_ns","execute_ns","total_ns","wall_ns","cpu_us","rss_kib",
                    "formed","broken","conflicts","resubmits"):
            record[key]=stats(row[key] for row in batch.values())[0]
        for key in ("total_ns","wall_ns"):
            stem=key[:-3]
            record[stem+"_issue_ratio"]=stats(r[key] for r in serial.values())[0]/record[key]
            ratios=[serial[seed][key]/row[key] for seed,row in batch.items()]
            record[stem+"_paired"],record[stem+"_q1"],record[stem+"_q3"]=stats(ratios)
        result.append(record)
    return result


def summarize(root, dest):
    data=read(root)
    results=summary(data)
    write_csv(dest/"summary.csv",results)
    write_csv(dest/"samples.csv",data)
    from .overview import table
    title="Issue #41 の固定結合モデルを HX90 で追試"
    grid=table(["版","セル","方式","人","分類 ms","更新 ms","合計 ms","逐次比","全工程 ms","全工程比","競合","再投入"],
               [[d["version"],f'{d["sites"]:,}',d["mode"],d["threads"],f'{d["schedule_ns"]/1e6:.3f}',
                 f'{d["execute_ns"]/1e6:.3f}',f'{d["total_ns"]/1e6:.3f}',f'{d["total_issue_ratio"]:.3f}',
                 f'{d["wall_ns"]/1e6:.3f}',f'{d["wall_issue_ratio"]:.3f}',d["conflicts"],d["resubmits"]]
                for d in results])
    body=f"""<!doctype html><html lang="ja"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1"><title>{title}</title>
<style>{(BASE/"style.css").read_text()} header>div{{display:block}}td{{white-space:nowrap}}</style></head>
<body><header><div><span class="kicker">EFFECTSTM　/　追加追試</span><h1>{title}</h1>
<p>{len(data)} 実行 · 400 万要求 · 5 シード · 1、2、3、4、5、7 人</p></div></header>
<main><section><a href="summary.csv">集計</a>　<a href="samples.csv">全点</a>　<a href="https://github.com/ytakano/effect_stm/issues/41#issuecomment-8033173302">元の追試</a>
<p>original32 は元コミットの 32 ビット版。current32 と current64 は今回の EffectSTM のセル別管理。
固定した左端ごとの結合を更新する。初期配置、全要求への応答と最終状態を内部で照合し、元の測定と生成・切断数を突合した。
ワーカーごとの CPU 固定と確認を加え、aligned と distributed の配分は元の 16 セル単位を維持した。
これは 32 ビット版で 128 バイト、64 ビット版で 256 バイト。HX90 のキャッシュラインは 64 バイト。
両規模の 2 人と 4 人では static と aligned の担当先が一致する。スレッド起動と CPU 固定の費用を含む。</p>
<p>合計は分類と更新を含む元の計時区間。全工程は入力の生成、ストア準備、結果照合、出力とプロセス起動・終了も含む。
比は元の報告と同じく serial の 5 回の時間中央値 ÷ 対象の中央値。同じ seed の対ごとの比も CSV に保存した。
global は結合ごとに順番を待ち、static と aligned は中央で振り分け、distributed は分類も分担する。</p>
{grid}<p>元ソース <a href="https://github.com/ytakano/effect_stm/blob/{COMMIT}/crates/effect-stm/examples/polymer_schedule.rs">{COMMIT[:12]}</a>。
この追試は G2 の直鎖・分岐モデルの速度比には含めない。</p></section></main></body></html>"""
    (dest/"report.html").write_text(body)
    print(len(data),"verified,",len(results),"conditions")


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action",choices=("plan","run","verify","summarize"))
    parser.add_argument("--root",type=Path,default=RUN)
    args=parser.parse_args()
    root=args.root
    if args.action=="plan":
        plan_run(root)
    elif args.action=="run":
        with (ROOT/".measurement.lock").open("a") as lock:
            fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
            collect(root)
        summarize(root,root)
    elif args.action=="summarize":
        summarize(root,root)
    else:
        with tempfile.TemporaryDirectory() as tmp:
            summarize(root,Path(tmp))
            for p in Path(tmp).iterdir():
                require(p.read_bytes()==(root/p.name).read_bytes(), "regeneration mismatch")


if __name__=="__main__":
    main()
