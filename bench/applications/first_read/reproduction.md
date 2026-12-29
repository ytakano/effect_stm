# 初読と1セル更新の比較を再現する

[結果](README.md) ｜ [測定方針](protocol.md) ｜ [比較図](../../../docs/first_read.html)

## 配布データを検査する

リポジトリのルートで Bash を使う。以下の検査には Python 3.12、Git、GNU patch と
GNU coreutils を使う。計測用の物理機、実行ファイル、管理者権限は不要。

```bash
set -eu
ROOT=$PWD
F=bench/applications/first_read
P=$ROOT/$F
M=bench.applications.first_read
(cd "$P" && sha256sum -c data.sha256)
python3 -B -m unittest discover -s "$F" -t .
for study in single leading compact combine early bound isolated
do
    python3 -B -m "$M.bundle" "$study" "$P/data/$study"
done
python3 -B -m "$M.series" verify "$P/data/series"
python3 -B -m "$M.series" verify "$P/data/series-repeat"
mkdir -p "$ROOT/target"
CHECK=$(mktemp -d "$ROOT/target/first-check.XXXXXXXX")
python3 -B -m "$M.gates" > "$CHECK/gates.csv"
cmp "$CHECK/gates.csv" "$P/data/gates.csv"
python3 -B -m "$M.contention" > "$CHECK/contention.csv"
cmp "$CHECK/contention.csv" "$P/data/contention.csv"
sh "$P/prepare.sh" combine "$CHECK/combine"
(
    cd "$CHECK/combine"
    python3 -B -m unittest "$M.test_series" "$M.test_dependent"
    python3 -B -m "$M.series" verify "$P/data/combined-series"
)
sh "$P/prepare.sh" early "$CHECK/early"
(
    cd "$CHECK/early"
    python3 -B -m unittest "$M.test_series" "$M.test_dependent"
    python3 -B -m "$M.series" verify "$P/data/early-series"
    python3 -B -m "$M.series" verify "$P/data/early-repeat"
)
sh "$P/prepare.sh" bound "$CHECK/bound"
(
    cd "$CHECK/bound"
    python3 -B -m unittest "$M.test_series" "$M.test_dependent"
    python3 -B -m "$M.series" verify "$P/data/bound-series"
    python3 -B -m "$M.series" verify "$P/data/bound-repeat"
    python3 -B -m unittest "$M.test_position" "$M.test_position_link"
    python3 -B -m "$M.position" verify "$P/data/position" \
        --series "$P/data/bound-series" --series "$P/data/bound-repeat"
    python3 -B -m "$M.position" verify "$P/data/position-repeat" \
        --series "$P/data/bound-series" --series "$P/data/bound-repeat"
)
sh "$P/prepare.sh" isolated "$CHECK/isolated"
(
    cd "$CHECK/isolated"
    python3 -B -m unittest "$M.test_series" "$M.test_dependent"
    python3 -B -m "$M.series" verify "$P/data/isolated-series"
    python3 -B -m "$M.series" verify "$P/data/isolated-repeat"
    GIT_CEILING_DIRECTORIES="$CHECK" git apply --no-index --whitespace=error - < "$P/caller.patch"
    python3 -B -m unittest "$M.test_position" "$M.test_position_link"
    for name in caller caller-repeat
    do
        python3 -B -m "$M.position" verify "$P/data/$name" --series "$P/data/isolated-series" \
            --series "$P/data/isolated-repeat"
    done
    GIT_CEILING_DIRECTORIES="$CHECK" git apply --no-index --whitespace=error - < "$P/confirm.patch"
    python3 -B - "$P/data/confirm" <<'PY'
from pathlib import Path
import sys
from bench.applications.first_read import eligibility

conditions, pairs = eligibility.verified(Path(sys.argv[1]))
assert len(conditions) == 6 and len(pairs) == 108
PY
)
python3 -B - <<'PY'
import gzip
from pathlib import Path
from bench.applications.records import decode, encode, require, unseal

data = Path("bench/applications/first_read/data")
def build(name):
    sample = decode(gzip.decompress((data / name / "samples.json.gz").read_bytes()))
    return unseal(sample)["build"]

for original, repeat in (("series", "series-repeat"), ("early-series", "early-repeat"),
                         ("bound-series", "bound-repeat"), ("position", "position-repeat"),
                         ("isolated-series", "isolated-repeat"), ("caller", "caller-repeat")):
    require(encode(build(original)) == encode(build(repeat)), "different release in repeated series")
PY
python3 -B -m "$M.graph" verify "$P/data/graph"
python3 -B -m "$M.graph_mutex" verify "$P/data/graph-mutex"
python3 -B -m "$M.short_mutex" verify "$P/data/short-mutex"
python3 -B -m "$M.short_mutex" verify "$P/data/short-mutex-repeat"
for layout in normal layout17 layout43
do
    python3 -B -m "$M.stamp_mutex" verify "$P/data/stamp-mutex/$layout.json.gz" \
        --csv "$P/data/stamp-mutex/$layout.csv"
done
python3 -B -m "$M.shared_graph.driver" verify "$P/data/shared-graph"
python3 -B -m "$M.eligibility"
python3 -B -m "$M.worker_choice"
python3 -B -m "$M.view" --check
python3 -B - <<'PY'
from pathlib import Path
from bench.applications.first_read import hits
from bench.applications.records import decode, require, unseal

path = Path("bench/applications/first_read/data/hits")
raw = unseal(decode((path / "raw.json").read_bytes()))
require(hits.results(raw) == (path / "hits.csv").read_bytes(), "different diagnostic counts")
PY
```

各実験の `manifest.json` と照合してから、圧縮した試料を展開し、方式の順、条件の網羅、
計測区間の重なり、試行数、入力とバイナリの識別情報を検査する。
`comparisons.csv` は処理率と p99 の比、成功割合と上限到達割合の差。
`counters.csv` は成功した1要求あたりの計数、`counter-pairs.csv` は各ブロックの中で取った比と差。
すべて再集計し、2bに対する[選別の集計](data/gates.csv)と
[競合時の試行費用](data/contention.csv)も配布表とバイト単位で照合する。試料の起動識別子はハッシュに置き換えてある。
補助試験の検査では、元の [probe.rs](../reuse/probe.rs) に [差分](dependent.patch)を適用して
計測時のソースと照合する。最初の17条件とその追試はルートから検査できる。
第4段階の27条件の検査には、[追加の差分](combine-series.patch)を適用した作業領域を使う。
第5段階とその追試には[早期終了用の変更](early-series.patch)まで、
第6段階と追試には[書込み上限を使う方式の変更](bound-series.patch)までを適用する。
第7段階と追試では[既読処理と読取り専用の確定を分けた4方式](isolated-series.patch)まで適用する。
[関数の配置を変えた追試](position.md)では2回分の16配置の記録、各ブロックの経過時間と
両方式の位置を個別に変えた比較も同じ作業領域で照合する。
各追試が元と同じビルドに基づくことは、配布試料のビルド情報を直接比較して確かめる。

[Mutex との比較](mutex.md)では、4アプリの各配置で無効になったブロックの全方式を除く。
Bayes と Yada の並列再生では、入力別の収録記録、各ワーカーの呼出し数、成功数、競合数、
試行上限と再投入の関係、読取り合計、区間と方式の順を検査する。
[集計器](eligibility.py)が両試験の保存記録から、同じブロック内の対を基に
[条件別の分類](data/eligibility/conditions.csv)と[判定に使う指標](data/eligibility/comparisons.csv)を作り直す。
[人数を選び直す集計](worker_choice.py)は最初の6組でワーカー数を選び、後の6組で
[比較した360行](data/worker-choice.csv)を再計算して照合する。
再集計できるのは各実行で保存した p99 どうしの比較までで、全呼出しの時系列は配布していない。
`prepare.sh` は元のコミットを `git archive` で取得する。生の時計記録やビルド成果物を
再検査する手順は後述する。

### Labyrinth の p99 をナノ秒で確かめる

[第1〜5段階の主条件](stamp.md#labyrinth-の-p99-をナノ秒で見る)について、ヒストグラムの丸め幅と
方式間の差をリポジトリのルートで確認する。1行目は比較した対の数、2bからの短縮量の最小と最大、
丸め幅を考慮した最小値。2行目は2b、matched、同じブロックでの短縮量の順に、配置・段階ごとに
求めた中央値の範囲を示す。各走行の記録済みの p99 を使用し、複数の走行の標本をまとめていない。

```bash
python3 -B - <<'PY'
from pathlib import Path
from statistics import median
from bench.applications.first_read import design, tables, view
from bench.applications.records import decode, require
import gzip

data = Path("bench/applications/first_read/data")
pairs, blocks = [], []
for study in ("single", "leading", "compact", "combine", "early"):
    rows, _ = view.verified_data(data / study, study)
    for layout in design.LAYOUTS:
        info = decode(gzip.decompress(rows[f"{layout}-screen.json.gz"]))
        tables.validate(info)
        sample, = [s for r, s in tables._conditions(info)
                   if (r["app"], r["input"], r["method"], r["workers"]) == ("labyrinth", 1, "ss", 7)]
        x, y = [[v["p99"] for v in sample[arm, "all"]] for arm in ("ordered", "matched")]
        require(len(x) == len(y) == 12, "expected 12 pairs")
        require(all(2048 <= v < 4096 and v % 64 == 63 for v in x + y), "unexpected bin")
        diff = [u - v for u, v in zip(x, y, strict=True)]
        pairs.extend(diff)
        blocks.append((median(x), median(y), median(diff)))
print(len(pairs), min(pairs), max(pairs), min(pairs) - 63)
print([(min(col), max(col)) for col in zip(*blocks, strict=True)])
PY
```

### STM が優位な条件での改善回数

[条件別の判定](data/eligibility/conditions.csv)で残った11条件の個々の対を数える。
処理率の比較は完了周の所要時間を使い、p99 が同じ対は短縮に数えない。
標準出力の各行は基準、比較先、指標、全対数、改善した対の数、同値の対の数、各配置・各条件での中央値の下限と上限の順。

```bash
python3 -B - <<'PY'
from bench.applications.first_read import eligibility as e, stamp_mutex as sm

conditions, _ = e.verified()
cases = e._stamp(e.DATA / "stamp-mutex")
pairs = []
for c in conditions:
    if c["suite"] != "stamp" or c["status"] != "eligible":
        continue
    rows = cases[c["app"], int(c["variant"]), c["workers"]]
    pairs.extend((rows, layout, seed) for layout in e.LAYOUTS for seed in range(1, e.BLOCKS + 1))
for base, arm in (("ordered", "matched"), ("ordered", "matched-ro"), ("matched", "matched-ro")):
    for metric in ("speed", "p99"):
        values = [(rows[layout, base, seed][metric], rows[layout, arm, seed][metric])
                  for rows, layout, seed in pairs]
        result = sm.paired_stats(metric, values)
        medians = [sm.paired_stats(metric, values[i:i + e.BLOCKS])["median"]
                   for i in range(0, len(values), e.BLOCKS)]
        print(base, arm, metric, result["n"], result["wins"], sum(a == b for a, b in values),
              float(min(medians)), float(max(medians)))
PY
```

### 私有セルの更新をワーカー別に確認する

[短い取引の補助比較](mutex.md#私有セルの更新で低下が再現するか)で、各ワーカー自身が20万回を処理した時間を使う。
成功件数は全員、全方式で同じ。このため各対の速度比は2bの時間を matched-ro の時間で割って求められる。
リポジトリのルートで実行すると、配置17について、実行ごとの最長時間を使った場合、
実行ごとの7人の中央値を使った場合、各 CPU を別々に比べた場合の最小・最大の順に
変化率（%）を出力する。起動の時刻差を含む処理率とは別の、原因を調べるための集計である。

```bash
python3 -B - <<'PY'
import gzip
from pathlib import Path
from statistics import median

from bench.applications.first_read import short_mutex as sm
from bench.applications.records import decode, unseal

for name in ("short-mutex", "short-mutex-repeat"):
    root = Path("bench/applications/first_read/data") / name
    sm.verify(root)
    records = unseal(decode(gzip.decompress((root / "samples.json.gz").read_bytes())))
    plans = list(sm.plans())
    trials = {}
    for rec in records["samples"]:
        i, retry, arm = rec["id"]
        plan = plans[i]
        assert retry == 0
        if plan["work"] == "private-inc" and plan["layout"] == "layout17":
            workers = rec["raw"]["data"]["records"]
            trials[plan["block"], arm] = [w["end"] - w["start"] for w in workers]

    def change(stat):
        ratios = [stat(trials[b, "ordered"]) / stat(trials[b, "matched-ro"])
                  for b in range(1, sm.BLOCKS + 1)]
        return 100 * (median(ratios) - 1)

    per_cpu = [change(lambda times: times[i]) for i in range(sm.N)]
    values = (change(max), change(median), min(per_cpu), max(per_cpu))
    print(name, *(f"{v:+.2f}" for v in values))
PY
```

## 計測環境とビルド

計測機は Ryzen 9 5900HX、Linux x86-64。CPU 0, 2, 4, 6, 8, 10, 12, 14 がオンラインで、
時計は HPET。既存の[実験機検査](../../hx90.py)と[実行環境の検査](../optimization/environment.py)を使う。
別の機種で同じ検査を通せるとは限らない。実測では stable rustc 1.99.1、Python 3.12.3、
perf 6.8.12、LLD、GNU binutils を使用した。別のビルドと計時を重ねない。

`perf stat` はプロセスのユーザー空間だけを対象とする。設定変更はスクリプトに含めていない。
実測時の `kernel.perf_event_paranoid` は2。[Linux の権限と測定範囲](https://docs.kernel.org/admin-guide/perf-security.html#unprivileged-users)
を参照。次の確認で稼働しないイベントがあれば、PMU の結果として扱えない。

```bash
cat /proc/sys/kernel/perf_event_paranoid
perf stat -e '{cycles:u,instructions:u,branches:u,branch-misses:u,cache-misses:u}:D' -- true
```

次のコマンドは空の作業領域に新たなソースとビルドを作る。
元のコミット `fe755e9254117379533d88bfa51a15bb031aa9a5` と
[既読版再利用の差分](../reuse/)を使い、そこに [4方式](trial.patch)、
[先頭への拡張](leading.patch)、[確定の変更](compact.patch)、
[併用と仮書込みの照合](combine.patch)、[読取り専用の確定](early.patch)、
[書込み上限からの選択](bound.patch)、[既読処理と確定の組合せ](isolated.patch)を順に適用する。
計数専用の [hits.patch](hits.patch) は先頭への拡張までを適用したソースを使う。
記録先は既存のものを上書きできない。

```bash
export STM_STUDY_ROOT=$ROOT
unset EFFECT_STM_TRIAL FIRST_PERF_DIR
mkdir -p "$ROOT/target" "$ROOT/results"
T=$(mktemp -d "$ROOT/target/first-read.XXXXXXXX")
OUT=$(mktemp -d "$ROOT/results/first-read.XXXXXXXX")
CPUS=0,2,4,6,8,10,12,14
for study in single leading compact combine early bound isolated counters
do
    sh "$P/prepare.sh" "$study" "$T/$study"
done
for study in single leading compact combine early bound isolated
do
    (
        cd "$T/$study"
        taskset -c "$CPUS" sh "$P/build.sh" "$T/$study-bin"
        taskset -c "$CPUS" python3 -B -m "$M.release" "$study" "$T/$study-bin"
    )
done
```

[リンク処理](link.py)が同じ入力ファイルを3回使い、並べ替えた2配置と通常配置を作る。
入力を前後で照合し、出力のハッシュが3つとも異なることを検査する。
[バイナリ検査](release.py)はビルド設定、STAMP のシンボルとリンクマップ、
短い取引の実行関数、1周の完走と入力を調べる。最終リンクを変える際には
実験の方式ごとに別の実行ファイルを作らない。方式を変えるときに同じバイナリを起動し直す。

## 計数と読取り列を準備する

```bash
(
    cd "$T/counters"
    taskset -c "$CPUS" cargo +stable build --locked --release -p stm-bench \
        --features first-study --bin stm-bench --target-dir "$T/counts-bin"
    binary=$T/counts-bin/release/stm-bench
    taskset -c "$CPUS" python3 -B -m "$M.hits" "$binary" "$OUT/hits"
    taskset -c "$CPUS" python3 -B -m "$M.hits" "$binary" "$OUT/hits" --check
)
(
    cd "$T/leading"
    taskset -c "$CPUS" python3 -B -m "$M.series" build "$T/leading-bin"
    python3 -B "$P/sites.py" "$T/leading-bin" > "$OUT/sites.csv"
)
(
    cd "$T/combine"
    taskset -c "$CPUS" python3 -B -m "$M.series" build "$T/combine-bin"
)
(
    cd "$T/early"
    taskset -c "$CPUS" python3 -B -m "$M.series" build "$T/early-bin"
)
(
    cd "$T/bound"
    taskset -c "$CPUS" python3 -B -m "$M.series" build "$T/bound-bin"
    python3 -B "$P/sites.py" --bound "$T/bound-bin" > "$OUT/bound-sites.csv"
)
(
    cd "$T/isolated"
    taskset -c "$CPUS" python3 -B -m "$M.series" build "$T/isolated-bin"
    python3 -B "$P/sites.py" --bound "$T/isolated-bin" > "$OUT/isolated-sites.csv"
    cmp "$OUT/bound-sites.csv" "$OUT/isolated-sites.csv"
)
for study in single leading compact combine early bound isolated
do
    python3 -B -m "$M.calls" "$study" "$T/$study-bin" > "$OUT/$study-calls.csv"
done
```

## 新しいデータを採取する

[測定ドライバ](run.py)は1配置、1段階をまとめて実行する。
下記の `pmu` はカウンタ、`synth` は短い取引、`screen` は STAMP、
`contend` は同じセルを同時に更新する補助条件。実験を分割して実行する場合にも、
同時に走らせる計測は1つに限る。`--stage pilot` と `--blocks 4`（6方式では6）で
動作確認を行える。試走の結果は12ブロックの表に含めない。

```bash
measure_first_read() {
    (
        study=$1
        layout=$2
        stage=$3
        cd "$T/$study"
        taskset -c 0 python3 -B -m "$M.run" "$T/$study-bin/$layout" \
            "$OUT/$study-$layout-$stage" --study "$study" --stage "$stage" --blocks 12
    )
}
measure_read_series() {
    (
        cd "$T/$1"
        taskset -c 0 python3 -B -m "$M.series" collect "$OUT/$2" --release "$T/$1-bin"
    )
}
for layout in normal layout17 layout43
do
    for stage in pmu synth screen
    do
        measure_first_read single "$layout" "$stage"
    done
done
measure_read_series leading series
for layout in normal layout17 layout43
do
    for stage in pmu synth
    do
        measure_first_read leading "$layout" "$stage"
        measure_first_read compact "$layout" "$stage"
    done
done
measure_read_series leading series-repeat
measure_read_series combine combined-series
for layout in normal layout17 layout43
do
    measure_first_read combine "$layout" pmu
    measure_first_read combine "$layout" synth
done
measure_read_series early early-series
for layout in normal layout17 layout43
do
    measure_first_read early "$layout" pmu
    measure_first_read early "$layout" synth
done
for layout in normal layout17 layout43
do
    for study in compact combine early
    do
        measure_first_read "$study" "$layout" contend
    done
    for study in leading compact combine early
    do
        measure_first_read "$study" "$layout" screen
    done
done
measure_read_series early early-repeat
measure_read_series bound bound-series
for layout in normal layout17 layout43
do
    measure_first_read bound "$layout" pmu
    measure_first_read bound "$layout" synth
done
measure_read_series bound bound-repeat
(
    cd "$T/bound"
    taskset -c "$CPUS" python3 -B -m "$M.position_link" build "$T/positions" --release "$T/bound-bin"
    taskset -c "$CPUS" python3 -B -m "$M.position_link" verify "$T/positions" --release "$T/bound-bin"
    taskset -c 0 python3 -B -m "$M.position" collect "$OUT/position" --release "$T/positions" \
        --series "$OUT/bound-series" --series "$OUT/bound-repeat"
)
for layout in normal layout17 layout43
do
    measure_first_read bound "$layout" contend
    measure_first_read bound "$layout" screen
done
(
    cd "$T/bound"
    taskset -c 0 python3 -B -m "$M.position" collect "$OUT/position-repeat" --release "$T/positions" \
        --series "$OUT/bound-series" --series "$OUT/bound-repeat"
)
measure_read_series isolated isolated-series
for layout in normal layout17 layout43
do
    for stage in pmu synth contend
    do
        measure_first_read isolated "$layout" "$stage"
    done
done
measure_read_series isolated isolated-repeat
```

第7段階では[読取り専用の確定だけを変える比較](protocol.md#既読版の再利用と読取り専用の確定を独立に変える確認)
の条件を満たした場合に STAMP を測る。以降の手順は全段階を実施した場合を示す。

```bash
for layout in normal layout17 layout43
do
    measure_first_read isolated "$layout" screen
done
```

PGO やソースの再コンパイルによる変化と混同しないように、同じ段階の比較では
確認した実行ファイルをそのまま使う。配置・段階を走らせた時刻は方式間の対応には使わない。
同じブロック内で処理率を比べる走行と呼出時間を比べる走行を分け、同じモードで比を取る。

## 生記録を再検査し表を作る

下の `run` は `--stage` を付けないため、性能の測り直しは行わない。
保存した入力、時計検査で棄却した回と取り直した回、完了記録を調べる。
短い取引と STAMP の結果をそれぞれの Rust バイナリの検査に渡し、採取時の表を再構成する。
読取り列では `--release` により、匿名化前の環境記録、ビルド入力、リンクした実行ファイルも照合する。

```bash
for study in single leading compact combine early bound isolated
do
    (
        cd "$T/$study"
        stages="pmu synth screen"
        case "$study" in compact|combine|early|bound|isolated) stages="$stages contend" ;; esac
        for stage in $stages
        do
            for layout in normal layout17 layout43
            do
                taskset -c 0 python3 -B -m "$M.run" "$T/$study-bin/$layout" \
                    "$OUT/$study-$layout-$stage"
            done
        done
    )
    python3 -B -m "$M.bundle" "$study" "$OUT/tables-$study" --collect "$OUT" "$study"
done
(
    cd "$T/leading"
    taskset -c 0 python3 -B -m "$M.series" verify "$OUT/series" --release "$T/leading-bin"
    taskset -c 0 python3 -B -m "$M.series" verify "$OUT/series-repeat" --release "$T/leading-bin"
)
(
    cd "$T/combine"
    taskset -c 0 python3 -B -m "$M.series" verify "$OUT/combined-series" --release "$T/combine-bin"
)
(
    cd "$T/early"
    taskset -c 0 python3 -B -m "$M.series" verify "$OUT/early-series" --release "$T/early-bin"
    taskset -c 0 python3 -B -m "$M.series" verify "$OUT/early-repeat" --release "$T/early-bin"
)
(
    cd "$T/bound"
    taskset -c 0 python3 -B -m "$M.series" verify "$OUT/bound-series" --release "$T/bound-bin"
    taskset -c 0 python3 -B -m "$M.series" verify "$OUT/bound-repeat" --release "$T/bound-bin"
    taskset -c 0 python3 -B -m "$M.position_link" verify "$T/positions" --release "$T/bound-bin"
    taskset -c 0 python3 -B -m "$M.position" verify "$OUT/position" --release "$T/positions" \
        --series "$OUT/bound-series" --series "$OUT/bound-repeat"
    taskset -c 0 python3 -B -m "$M.position" verify "$OUT/position-repeat" --release "$T/positions" \
        --series "$OUT/bound-series" --series "$OUT/bound-repeat"
)
(
    cd "$T/isolated"
    taskset -c 0 python3 -B -m "$M.series" verify "$OUT/isolated-series" --release "$T/isolated-bin"
    taskset -c 0 python3 -B -m "$M.series" verify "$OUT/isolated-repeat" --release "$T/isolated-bin"
)
```

[配置の作成と照合](position_link.py)は、同一リリースのオブジェクトと
通常リンクのハッシュが一致し、計時用の2関数と探索ループの命令列を特定できる環境に限る。
コンパイラやターゲットを変えた場合には、この検査が通らないことがある。
この制約は第6段階の追加診断だけに関係する。先に示した配布データの再集計には再リンクは要らない。

### 第7段階での探索ループの位置を確認する

[探索ループの比較](position.md)では、第6段階の通常配置にあった読取り関数と、
第7段階の補助試験で計時した取引が実際に呼ぶ関数を照合した。
第7段階についても2か所の直接呼出先を追い、関数全体のうち命令ポインタ相対の変位を除いた部分と、
探索ループの位置と命令列を比べた。[記録した結果](data/code/isolated-position.csv)には
アドレス、探索ループ先頭の64バイトに対する位置と、変位を除いた機械語のハッシュがある。
加えて第7段階の `probe` と確定処理の `finish` を、各関数内の直接呼出しと
RIP 相対参照の変位だけ0にして4方式×3配置で照合する。変位の参照先は一致を求めない。
次の検査は元の2段階と同じ機械語が生成された場合に使える。

```bash
python3 -B - "$T/isolated-bin" "$OUT/isolated-series" "$OUT/position" \
    > "$OUT/isolated-position.csv" <<'PY'
import csv
import gzip
from pathlib import Path
import subprocess
import sys
from bench.applications.first_read import calls, design, position_link as link, release
from bench.applications.records import decode, file_hash, require, unseal

root, isolated, position = map(Path, sys.argv[1:])
def build(directory):
    return unseal(decode(gzip.decompress((directory / "samples.json.gz").read_bytes())))["build"]

shapes = {}
def check_shape(kind, instructions, expected_bytes):
    normalized = bytearray()
    for _, raw, op, arg in instructions:
        if (op in ("call", "callq") and raw[0] == 0xe8) or "%rip" in arg:
            require(raw[:-4].hex() in {"e8", "488d0d", "488d15", "488d3d", "4c8d05", "ff15"},
                    f"unexpected {kind} reference")
            raw = raw[:-4] + bytes(4)
        normalized.extend(raw)
    require(len(normalized) == expected_bytes and shapes.setdefault(kind, bytes(normalized)) == normalized,
            f"different {kind} instructions")

reference = build(position)["control"]["reads"]
binaries = build(isolated)["link"]["outputs"]
writer = csv.writer(sys.stdout, lineterminator="\n")
writer.writerow(("layout", "arm", "caller", "read", "loop_mod64", "size", "normalized"))
ss = "stm_backends::wide::ss_stm::"
common = f"stm_backends::atomic::Native, {ss}History"
for layout in design.LAYOUTS:
    exe = root / layout / "bin/ordered/read_series"
    require(file_hash(exe) == binaries[layout], "different executable")
    entries = calls.symbols(subprocess.check_output(["nm", "-nSC", "--defined-only", exe]))
    found = {}
    for arm in design.ARMS["isolated"]:
        name = f"<series::log_tx::probe::Call<{ss}Bounded<{common}{release.HISTORY[arm]}>, 65>>::run::<64, 64>"
        caller, = [(pc, size) for pc, syms in entries.items() for size, n in syms if n == name]
        targets, finishes = [], []
        instructions = list(link.instructions(exe, *caller))
        check_shape("probe", instructions, 2629)
        for pc, raw, op, _ in instructions:
            if op in ("call", "callq") and raw[0] == 0xe8:
                dest = link.destination(pc, raw)
                for size, symbol in entries.get(dest, ()):
                    if symbol.startswith(f"<{ss}Tx<65, 64, 64, {common}") and symbol.endswith("::read"):
                        targets.append((dest, size))
                    if symbol.startswith(f"<{ss}Tx<65, 64, 64, {common}") and symbol.endswith("::finish"):
                        finishes.append((dest, size))
        require(len(finishes) == 2 and finishes[0] == finishes[1], "unexpected finish calls")
        check_shape("finish", link.instructions(exe, *finishes[0]), 1139)
        require(len(targets) == 2 and targets[0] == targets[1], "unexpected timed calls")
        addr, size = targets[0]
        group = "bound" if arm in ("matched", "matched-ro") else "ordered"
        require(found.setdefault(group, addr) == addr, "different target within group")
        info = link.inspect_read(exe, group, addr, size)
        for k in ("size", "normalized", "loop_offset", "loop_sha256"):
            require(info[k] == reference[group][k], f"unexpected {arm} {k}")
        writer.writerow((layout, arm, hex(caller[0]), hex(addr),
                         (addr + info["loop_offset"]) % 64, size, info["normalized"]))
PY
```

### 第7段階の取引本体を移動する追加診断

第7段階のビルドと2回の読取り列の測定が終わった後で行う。
[位置を変える対象の切替え](caller.patch)は第7段階の隔離した作業領域だけに適用する。
同じビルド時の絶対パスが必要になるため、ビルド後は作業領域を移動しない。

```bash
(
    cd "$T/isolated"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$P/caller.patch"
    python3 -B -m unittest "$M.test_position" "$M.test_position_link"
    taskset -c "$CPUS" python3 -B -m "$M.position_link" build "$T/caller" --release "$T/isolated-bin"
    taskset -c "$CPUS" python3 -B -m "$M.position_link" verify "$T/caller" --release "$T/isolated-bin"
    for name in caller caller-repeat
    do
        for step in collect verify
        do
            taskset -c 0 python3 -B -m "$M.position" "$step" "$OUT/$name" --release "$T/caller" \
                --series "$OUT/isolated-series" --series "$OUT/isolated-repeat"
        done
    done
)
```

## 記録済みの共有操作列で対象数を求め、4方式を比較する

[前の実験の基本入力](../reuse/reproduction.md)と[追加入力](../reuse/extra.py)を再利用する。
`BASE` と `EXTRA` はそれぞれ `inputs.json` と変換済みのバイナリがあるディレクトリに合わせる。
4入力×2通りの番号付けと、6入力×1通りの計14本を使う。
14本全てで取引ごとの読書きの集合と仮書込みの位置を調べる。
このうち基本の8本では、4方式を同じ実行ファイルに含めて再生する。
元の [replay.rs](../selection/graph/replay.rs) と [変更箇所](graph.patch)を使う。
下記はルートから実行する。

```bash
BASE=$ROOT/results/ss-selection-graph-01/formats
EXTRA=$ROOT/target/ss-reuse/extra-formats-01
taskset -c 0 python3 -B -m "$M.opportunities" "$BASE" "$EXTRA" > "$OUT/opportunities.csv"
cmp "$P/data/opportunities.csv" "$OUT/opportunities.csv"
taskset -c "$CPUS" python3 -B -m "$M.graph" build "$T/combine-bin"
taskset -c 0 python3 -B -m "$M.graph" collect "$OUT/graph" --release "$T/combine-bin" --inputs "$BASE"
taskset -c 0 python3 -B -m "$M.graph" verify "$OUT/graph" --release "$T/combine-bin"
```

## 競合のある条件で単一の Mutex と比較する

[測定方法と判定基準](mutex.md)の比較。4アプリには第7段階の実行ファイルをそのまま使う。
追加する2つの再生器はリンク時のファイル名を共有する。第7段階を各1部ずつコピーし、
それぞれに別々の再生器を追加する。再生器と4アプリでは同じ第7段階の Rust ライブラリを使う。

[STAMP 原版のリビジョン](../selection/graph/README.md)があるローカルの Git リポジトリを
`STAMP` に指定する。ワーカー数ごとに原版で2回収録し、操作列と要約を照合する。
`BASE` は前節の1ワーカー用の記録を指す。以下はリポジトリのルートで実行する。

```bash
STAMP="$ROOT/target/stamp-dev/original"
git -C "$STAMP" cat-file -e '9222e2707e598448d90112991a3a90544469d4b4^{commit}'
taskset -c 14 python3 -B -m "$M.shared_graph.capture" "$STAMP" "$T/shared-inputs" \
    --workers 1 3 5 7 --cases bayes-small yada-small yada-large bayes-large
for name in graph-mutex shared-graph
do
    cp -a --reflink=auto "$T/isolated-bin" "$T/$name-bin"
done
taskset -c 14 python3 -B -m "$M.graph_mutex" build "$T/graph-mutex-bin"
taskset -c 14 python3 -B -m "$M.shared_graph.driver" build "$T/shared-graph-bin"
```

4アプリでは処理率と全呼出しの遅延を別々に測る。
途中で時計の検査に失敗した場合は、そのブロックの当該計測モードを全方式まとめて取り直す。
計時を開始する前に、他のテストとビルドを終える。

```bash
for layout in normal layout17 layout43
do
    for step in collect verify
    do
        taskset -c 0 python3 -B -m "$M.stamp_mutex" "$step" "$OUT/stamp-mutex/$layout" \
            --release "$T/isolated-bin/$layout" --source "$T/isolated"
    done
done
taskset -c 0 python3 -B -m "$M.graph_mutex" collect "$OUT/graph-mutex" \
    --release "$T/graph-mutex-bin" --inputs "$BASE"
taskset -c 0 python3 -B -m "$M.graph_mutex" verify "$OUT/graph-mutex" --release "$T/graph-mutex-bin"
```

並列再生の試走は `--blocks 1 --layouts normal` とし、小・大の順に
Bayes は256・24周、Yada は4・1周で各実行の長さを確認した。
本測定は独立した出力先を使い、入力・ワーカーごとに周回数を固定する。
全方式と処理率・遅延の両実行で同じ周回数を使う。

```bash
taskset -c 0 python3 -B -m "$M.shared_graph.driver" collect "$OUT/shared-graph" \
    --release "$T/shared-graph-bin" --inputs "$T/shared-inputs" --blocks 12 \
    --rounds bayes-small-w1=1024 bayes-small-w3=512 bayes-small-w5=512 bayes-small-w7=512 \
             bayes-large-w1=96 bayes-large-w3=48 bayes-large-w5=48 bayes-large-w7=48 \
             yada-small-w1=20 yada-small-w3=16 yada-small-w5=16 yada-small-w7=16 \
             yada-large-w1=2 yada-large-w3=2 yada-large-w5=2 yada-large-w7=2
taskset -c 0 python3 -B -m "$M.shared_graph.driver" verify "$OUT/shared-graph" \
    --release "$T/shared-graph-bin" --inputs "$T/shared-inputs"
```

事前校正の後で計測中に異常を検出したときは、取得済みの標本と異常の証拠を
出力先とは別の `.failed-*.json.gz` に残し、正常な一式は公開しない。
事前校正自体の失敗はこの記録に含まれない。実行ファイル付きの検査では、
校正と各ワーカーの検査記録から、基準時計に対するずれとコア間の変化も再検査する。
配布試料だけでの検査は、校正への対応と検査点の順序・回数などの照合に限る。

下記では新しく測った結果だけを使い、配布中の記録を上書きせずに判定表を作る。

```bash
mkdir -p "$OUT/comparison/stamp-mutex" "$OUT/comparison/shared-graph"
for layout in normal layout17 layout43
do
    cp "$OUT/stamp-mutex/$layout/portable.json.gz" "$OUT/comparison/stamp-mutex/$layout.json.gz"
    cp "$OUT/stamp-mutex/$layout/summary.csv" "$OUT/comparison/stamp-mutex/$layout.csv"
done
for file in samples.json.gz comparisons.csv medians.csv
do
    cp "$OUT/shared-graph/$file" "$OUT/comparison/shared-graph/"
done
python3 -B - "$OUT/comparison" <<'PY'
from pathlib import Path
import sys
from bench.applications.first_read import eligibility, tables, worker_choice

root = Path(sys.argv[1])
(root / "eligibility").mkdir()
for name, rows in zip(eligibility.FILES, eligibility.summarize(root), strict=True):
    (root / "eligibility" / name).write_bytes(tables.csv_bytes(rows))
eligibility.verified(root)
choices = worker_choice.summarize(eligibility._stamp(root / "stamp-mutex"))
(root / "worker-choice.csv").write_bytes(tables.csv_bytes(choices))
PY
```

### 短い取引での補助比較

[取引と検査の追加差分](short_mutex.patch)は専用のディレクトリにだけ適用する。
読取り8件、各自のセルの更新、同じセルの更新について7ワーカーで成功処理率を比べる。
初回に各自のセルの更新で2bからの低下が見られたため、同じ実行ファイルと順序で3条件とも再測定した。
時計で無効になった場合は同じ4方式の組全体を取り直す。

```bash
sh "$P/prepare.sh" isolated "$T/isolated-short"
(
    cd "$T/isolated-short"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$P/short_mutex.patch"
)
taskset -c 14 python3 -B -m "$M.short_mutex" build "$T/short-mutex-bin" \
    --source "$T/isolated-short" --base "$T/isolated-bin"
for name in short-mutex short-mutex-repeat
do
    for step in collect verify
    do
        taskset -c 0 python3 -B -m "$M.short_mutex" "$step" "$OUT/$name" --release "$T/short-mutex-bin"
    done
done
```

### STM が優位だった条件でシードと順序を変更する

[追試](mutex.md#追試の対象)では[対象条件とシードを変えるパッチ](confirm.patch)を
制御用の別の作業領域に適用する。ビルド済みの第7段階の実行ファイルはそのまま使う。
初回と配置の順を反対にし、4方式を実行する順も変える。

```bash
sh "$P/prepare.sh" isolated "$T/confirm"
(
    cd "$T/confirm"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$P/confirm.patch"
    mkdir -p "$F/data/stamp-mutex"
    for layout in layout43 layout17 normal
    do
        for step in collect verify
        do
            taskset -c 0 python3 -B -m "$M.stamp_mutex" "$step" "$OUT/confirm/$layout" \
                --release "$T/isolated-bin/$layout" --source "$T/isolated"
        done
        cp "$OUT/confirm/$layout/portable.json.gz" "$F/data/stamp-mutex/$layout.json.gz"
        cp "$OUT/confirm/$layout/summary.csv" "$F/data/stamp-mutex/$layout.csv"
    done
    python3 -B -m "$M.eligibility" --out "$F/data/eligibility"
    python3 -B -m "$M.eligibility"
    cp -a "$F/data/eligibility" "$OUT/confirm/"
)
```

## 競合時の動作を検査する

計測済みのディレクトリとは別に、確定短縮を含むソースに
[試験用の差分](interleavings.patch)を追加する。観測用バックエンドに方式を指定し、
テスト側の `Observed` で単一・先頭ヒントを同じように中継する。
試験ごとに32ビット版と64ビット版の両方で競合を起こす。
長時間の網羅探索は含めない。

```bash
for study in compact combine early bound isolated
do
    sh "$P/prepare.sh" "$study" "$T/races-$study"
    (
        cd "$T/races-$study"
        export GIT_CEILING_DIRECTORIES=$T
        git apply --no-index --whitespace=error - < "$P/interleavings.patch"
        if [ "$study" != compact ]; then
            git apply --no-index --whitespace=error - < "$P/combine-races.patch"
        fi
        if [ "$study" = early ] || [ "$study" = bound ] || [ "$study" = isolated ]; then
            git apply --no-index --whitespace=error - < "$P/early-races.patch"
        fi
        if [ "$study" = bound ] || [ "$study" = isolated ]; then
            git apply --no-index --whitespace=error - < "$P/bound-races.patch"
        fi
        if [ "$study" = isolated ]; then
            git apply --no-index --whitespace=error - < "$P/isolated-races.patch"
        fi
        cargo +stable fmt --all -- --check
        features=first-study-model,version32,version64,version-groups
        cargo +stable test --locked -p stm-conformance --features "$features" \
            --test opacity -- first_study --skip exhaustive_
        cargo +stable clippy --locked -p stm-conformance --features "$features" \
            --test opacity -- -D warnings
    )
done
```

`first-study-model` はこの試験専用。第4段階以降は[末尾と先頭を読む競合試験](combine-races.patch)を含む。
第5段階以降では[読取りから確定までの間に別の取引が更新する試験](early-races.patch)も行う。
第6段階以降では[生成されたヒントの伝達](bound-races.patch)を調べる。
第7段階では[初読の短縮を使わない4方式での試験](isolated-races.patch)を追加する。
いずれの性能計測用のビルドにもこの機能を含めていない。
通常の検査には[リポジトリの開発手順](../../../AGENTS.md)を使う。
