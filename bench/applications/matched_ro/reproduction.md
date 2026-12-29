# matched-ro の追加実験を再現する

[実験計画](protocol.md) ｜ [関数配置の診断](diagnosis.md) ｜ [前回の実行環境](../first_read/reproduction.md#計測環境とビルド)

Bash でリポジトリのルートから実行する。各節で最初の変数を引き継ぐ。
[展開スクリプト](prepare.sh)は2bを導入した `fe755e9254117379533d88bfa51a15bb031aa9a5`
から作った専用ディレクトリだけを変更する。作業ツリーのクレートにはパッチを当てない。

```bash
set -eu
ROOT=$(git rev-parse --show-toplevel)
cd "$ROOT"
export STM_STUDY_ROOT=$ROOT PYTHONDONTWRITEBYTECODE=1
unset EFFECT_STM_TRIAL FIRST_PERF_DIR
M=bench.applications.first_read
U=bench.applications.matched_ro
F=bench/applications/first_read
P="$ROOT/$F"
Q="$ROOT/bench/applications/matched_ro"
D="$Q/data"
mkdir -p "$ROOT/target"
T=$(mktemp -d "$ROOT/target/matched-ro.XXXXXXXX")
CPUS=0,2,4,6,8,10,12,14
sh "$Q/prepare.sh" trial "$T/src"
sh "$Q/prepare.sh" trial "$T/recheck"
(
    cd "$T/recheck"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$Q/recheck.patch"
)
sh "$Q/prepare.sh" trial "$T/conditional"
(
    cd "$T/conditional"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$Q/conditional.patch"
)
for suite in focus isolate request; do
    sh "$Q/prepare.sh" trial "$T/$suite"
    (
        cd "$T/$suite"
        export GIT_CEILING_DIRECTORIES="$T"
        git apply --no-index --whitespace=error - < "$Q/conditional.patch"
        if [ "$suite" = request ]; then
            git apply --no-index --whitespace=error - < "$Q/request-meter.patch"
        fi
        git apply --no-index --whitespace=error - < "$Q/$suite.patch"
    )
done
```

## 配布データだけを検査する

実行ファイル、性能カウンタ、実機の設定は不要。保存した全標本から集計表を作り直す。
展開先の Python コードで `updates` 用の条件や順序を検査する。
過去の方式向けのテストは元のツリーに対応し、追加実験のパッチは
[専用テスト](test_stamp.py)で適用して調べる。

```bash
(cd "$Q" && sha256sum -c data.sha256)
python3 -B -m unittest discover -s bench/applications/matched_ro -t .
python3 -B -m "$U.cost" verify "$D/cost"
for name in placement placement-repeat; do
    python3 -B -m "$U.placement" verify "$D/$name"
done
python3 -B -m "$U.alias" check "$D/alias"
(
    cd "$T/src"
    for name in robust robust-repeat; do
        python3 -B -m "$M.robust" verify "$D/$name"
    done
    python3 -B -m "$M.bundle" updates "$D/updates"
    python3 -B -m bench.applications.matched_mixed.alias check "$D/mixed"
    python3 -B -m "$M.short_mutex" verify "$D/short"
    for suite in pilot active conditional; do
        for layout in normal layout17 layout43; do
            dir="$D/$suite/stamp-mutex"
            python3 -B -m "$M.stamp_mutex" verify "$dir/$layout.json.gz" --csv "$dir/$layout.csv"
        done
        python3 -B -m "$M.eligibility" --data "$D/$suite"
    done
)
(
    cd "$T/recheck"
    dir="$D/recheck/stamp-mutex"
    for layout in normal layout17 layout43; do
        python3 -B -m "$M.stamp_mutex" verify "$dir/$layout.json.gz" --csv "$dir/$layout.csv"
    done
    python3 -B -m "$M.eligibility" --data "$D/recheck"
)
for suite in focus isolate request; do
    (
        cd "$T/$suite"
        dir="$D/$suite/stamp-mutex"
        for layout in normal layout17 layout43; do
            python3 -B -m "$M.stamp_mutex" verify "$dir/$layout.json.gz" --csv "$dir/$layout.csv"
        done
        python3 -B -m "$M.eligibility" --data "$D/$suite"
    )
done
python3 -B -m "$U.request" --out "$T/requests.csv"
cmp "$T/requests.csv" "$D/request/requests.csv"
python3 -B -m "$U.request"
python3 -B -m "$U.followup" --out "$T/followup"
cmp "$T/followup/calls.csv" "$D/focus/calls.csv"
cmp "$T/followup/decision.csv" "$D/focus/decision.csv"
cmp "$T/followup/attribution.csv" "$D/isolate/attribution.csv"
python3 -B -m "$U.followup"
python3 -B -m "$U.resolution" --out "$T/resolution.csv"
cmp "$T/resolution.csv" "$D/resolution.csv"
python3 -B -m "$U.resolution"
python3 -B -m "$U.check" --recheck
python3 -B -m "$U.check" --recheck --out "$T/recheck.csv"
cmp "$T/recheck.csv" "$D/recheck/decision.csv"
python3 -B -m "$U.check"
python3 -B -m "$U.conditional"
python3 -B -m "$U.view" --check
python3 -B -m "$U.check" --out "$T/decision.csv"
cmp "$T/decision.csv" "$D/decision.csv"
python3 -B -m "$U.conditional" --out "$T/screen.csv"
cmp "$T/screen.csv" "$D/conditional/screen.csv"
```

配布用の記録は、収集時のプロセスの実行やハードウェア設定を独立に証明するものではない。
[初回と追試の横断検査](check.py)では同じビルドと起動環境を確認し、採取区間の重複を拒否する。
固定・混在の添字、追加配置の実行に同じ STM ライブラリを用いたかも照合する。
[採否の目安に対する判定表](data/decision.csv)に11条件 × 3配置 × 2候補の66行を記録する。
条件が Mutex より優位かどうかと、2bに対する4指標が目安の範囲内かどうかは別々に検査する。
[元のソースとの照合](#配布ファイルに対応するソースの確認)も再コンパイル不要で実行できる。
元の記録との突合と、実行ファイルを使う再検査は収集した機械で行った。
タイムスタンプ、ハッシュ、丸め前の値を使っているため、別の機械で同じ速度になる保証はない。

### 対ごとの勝数と測定区間

各配置の中央値と、生の対で比較して速かった件数は異なる。
主実験（396対・33組）、Intruder の確認（144対・12組）、寄与の切り分け（36対・3組）について、
良化した対の数と同値の数、各組の中央値で良化した数と同値の数、
処理率は第3順位、p99 は第10順位も良化した組の数を順に表示する。
入力・方式・計時設定を照合した標本だけを使い、時計の検査で再実行した場合は
4方式がそろって合格した回だけを用いる。測定区間の重複検査には、棄却した回も含める。
最後に、Vacation 入力0・7人の配置43について、全呼出しの平均、p95、p99 の
pair-ro の2b比の変化率（%）と、5%を超えて悪化した対の数を表示する。

```bash
for suite in active focus isolate; do
    src="$T/$suite"
    if [ "$suite" = active ]; then src="$T/src"; fi
    echo "$suite"
    (
        cd "$src"
        python3 -B - "$D/$suite/stamp-mutex" <<'PY'
from bench.applications.first_read import eligibility as e
from itertools import combinations, product
from statistics import median
from pathlib import Path
import sys
cases, arms, blocks = e._stamp(Path(sys.argv[1]))
for left, right in combinations(arms, 2):
    for key in ("speed", "p99"):
        wins = ties = improved = equal = strong = 0
        for group, layout in product(cases.values(), e.LAYOUTS):
            ratios = sorted(group[layout, right, b][key] / group[layout, left, b][key]
                            for b in range(1, blocks + 1))
            faster = (lambda x: x > 1) if key == "speed" else (lambda x: x < 1)
            wins += sum(map(faster, ratios))
            ties += ratios.count(1)
            improved += faster(median(ratios))
            equal += median(ratios) == 1
            strong += faster(ratios[2 if key == "speed" else -3])
        print(left, right, key, wins, ties, improved, equal, strong)
PY
    )
done
python3 -B - "$D" <<'PY'
from bench.applications.matched_ro.check import read, LAYOUTS
from bench.applications.optimization.environment import disjoint
from bench.applications.records import require
from pathlib import Path
import sys
intervals = []
boots = set()
for name in ("pilot", "active", "recheck", "conditional", "focus", "isolate", "request"):
    for layout in LAYOUTS:
        data = read(Path(sys.argv[1])/name/"stamp-mutex"/(layout+".json.gz"))
        boots.add(data["environment"]["boot"])
        intervals.extend((r["raw"]["start"], r["raw"]["end"]) for r in data["records"])
require(len(boots) == 1, "different boots")
disjoint(intervals)
print(len(intervals), "non-overlapping processes")

from statistics import median

for name in ("active", "recheck"):
    data = read(Path(sys.argv[1])/name/"stamp-mutex/layout43.json.gz")
    valid = {r["id"][0]: r["id"][1] for r in data["records"]}
    latency = {}
    for record in data["records"]:
        index, retry, arm = record["id"]
        if retry != valid[index]:
            continue
        for row in record["raw"]["data"]:
            c = row["case"]
            if (c["app"], c["variant"], c["workers"], c["mode"]) == ("vacation", 0, 7, "all"):
                latency[index, arm] = row["latency"]["all"]
    for k in ("mean", "p95", "p99"):
        ratio = [t[k] / latency[i, "ordered"][k] for (i, a), t in latency.items() if a == "pair-ro"]
        require(len(ratio) == 12, "missing pairs")
        print(name, k, 100*(median(ratio)-1), sum(x > 1.05 for x in ratio))
PY
```

## 計測を行う場合の準備

[実験機の前提](../first_read/reproduction.md#計測環境とビルド)を満たす Linux ホストを使う。
再測定した集計表に対しては `--data "$OUT"` で入力先を指定する。省略時は配布データを読む。
この実験では Ryzen 9 5900HX の物理コア8個、HPET、固定した周波数で測定した。
制御用は CPU 0、ワーカーは 2, 4, 6, 8, 10, 12, 14。添字を変える補助診断では CPU 6 を使う。
ビルドと測定は別々に行い、同時に複数の測定を走らせない。
測定先は各回で新設する。中断した回の残りと新しい回を連結しない。

```bash
mkdir -p "$ROOT/results"
OUT=$(mktemp -d "$ROOT/results/matched-ro.XXXXXXXX")
perf stat -e '{cycles:u,instructions:u,branches:u,branch-misses:u,cache-misses:u}:D' -- true
rustc +stable -Vv
python3 --version
perf --version
```

## 前回の実行ファイルと関数の配置

[第7段階](../first_read/isolated.patch)のビルドと
[前回の短い取引](../first_read/reproduction.md#短い取引での補助比較)を使う。
実行ファイルのハッシュが前回の記録と異なる場合、同じ実行ファイルの診断としては受け付けない。
機械語やシンボルが変わった場合は [対象の照合](layout.py) も見直す必要がある。

```bash
sh "$P/prepare.sh" isolated "$T/isolated"
(
    cd "$T/isolated"
    taskset -c "$CPUS" sh "$F/build.sh" "$T/isolated-bin"
    taskset -c "$CPUS" python3 -B -m "$M.release" isolated "$T/isolated-bin"
)
sh "$P/prepare.sh" isolated "$T/short"
(
    cd "$T/short"
    GIT_CEILING_DIRECTORIES="$T" git apply --no-index --whitespace=error - < "$P/short_mutex.patch"
)
taskset -c 14 python3 -B -m "$M.short_mutex" build "$T/original" \
    --base "$T/isolated-bin" --source "$T/short"
taskset -c 0 python3 -B -m "$U.layout" build "$T/controlled" \
    --source "$T/short" --base "$T/isolated-bin" --original "$T/original"
taskset -c 0 python3 -B -m "$U.layout" verify "$T/controlled"
for step in collect verify; do
    taskset -c 0 python3 -B -m "$U.cost" "$step" "$OUT/cost" --release "$T/original"
done
for name in placement placement-repeat; do
    for step in collect verify; do
        taskset -c 0 python3 -B -m "$U.placement" "$step" "$OUT/$name" --release "$T/controlled"
    done
done
```

各回から `samples.json.gz` と `comparisons.csv`、配置の試験ではさらに
`blocks.csv` と `contrasts.csv` を配布する。個別の起動記録や機械の識別子は配布しない。

## 改善候補のビルド

[単一書込みのヒント](pair.patch) と [実験用の型](arms.patch) を使う。
[実行ファイルの検査](audit.patch)では、`split-ro` と `pair-ro` の2組の関数が
それぞれ1個の本体を共有する場合を扱う。Intruder の `consumed` と K-means の `load`
が対象で、両名がシンボル表とリンクマップにあり、開始位置・長さが同じで、各方式の
呼出し先が正しいことを条件とする。実験用コードからこの名前を調べることはない。

```bash
(
    cd "$T/src"
    taskset -c "$CPUS" sh "$F/build.sh" "$T/bin"
    taskset -c "$CPUS" python3 -B -m "$M.release" updates "$T/bin"
)
taskset -c 6 python3 -B -m "$U.alias" build "$T/alias-bin" "$T/bin"
(
    cd "$T/src"
    taskset -c 6 python3 -B -m bench.applications.matched_mixed.alias build "$T/mixed-bin" "$T/bin"
)
```

## 短い取引の収集と検算

試走、6条件、カウンタ、競合の各段階で同じ [実行計画](screen.patch) を使う。
試走の4ブロックは別に保存する。12ブロックでは短い取引の6条件と競合の1条件で
速度用と全呼出しの遅延用を別々に実行する。カウンタは1人での4条件を対象にする。
`private-inc` はワーカーごとのセル、`hot-inc` は全員が同じセルを使う。
個別の呼出しでの試行上限は8で、この合成負荷は上限に達した要求を再投入しない。

```bash
(
    cd "$T/src"
    for stage in pilot synth pmu contend; do
        blocks=12
        if [ "$stage" = pilot ]; then blocks=4; fi
        for layout in normal layout17 layout43; do
            dir="$OUT/updates-$layout-$stage"
            taskset -c 0 python3 -B -m "$M.run" "$T/bin/$layout" "$dir" \
                --study updates --stage "$stage" --blocks "$blocks"
            taskset -c 0 python3 -B -m "$M.run" "$T/bin/$layout" "$dir"
        done
    done
    python3 -B -m "$M.bundle" updates "$OUT/updates" --collect "$OUT" updates
)
mkdir "$OUT/private-pilot"
for layout in normal layout17 layout43; do
    cp "$OUT/updates-$layout-pilot/verified.json.gz" "$OUT/private-pilot/$layout.json.gz"
done
```

[4ブロックの結果](data/private-pilot/comparisons.csv)は次の手順で再計算できる。

```bash
(
    cd "$T/src"
    python3 -B - "$D" <<'PY'
from bench.applications.first_read import design, tables
from bench.applications.records import decode, require
from pathlib import Path
import gzip, sys
data = Path(sys.argv[1])
p = data / "private-pilot"
rows = []
for layout in design.LAYOUTS:
    h = decode(gzip.decompress((p / (layout+".json.gz")).read_bytes()))
    require((h["study"], h["stage"], h["blocks"], h["layout"]) ==
            ("updates", "pilot", 4, layout), "wrong pilot")
    rows.extend(tables.summary(h))
    a = decode((data / "updates/artifacts.json").read_bytes())[layout]
    require(all(h[k] == a[k] for k in ("binary", "short")), "changed binary")
require(tables.csv_bytes(rows) == (p / "comparisons.csv").read_bytes(), "different pilot results")
PY
)
```

### 独立した配置と添字の追加確認

[短い取引を単独ビルドするドライバ](robust.py)は `trial` 展開時に
`bench/applications/first_read` に配置される。使用するライブラリが
Cargo ビルドのリンク入力と一致することを照合する。
[添字の異なるコピー](alias.rs)は[専用ドライバ](alias.py)で計測する。
[混在入力](mixed.patch)は同じファイルのコピーに差分を当てた上で、別のモジュールに配置する。
実測の後に追加したライブラリ照合は、保存済みの両ビルドについても実行した。

```bash
(
    cd "$T/src"
    taskset -c 6 python3 -B -m "$M.robust" build "$T/standalone" --base "$T/bin"
    for name in robust robust-repeat; do
        for step in collect verify; do
            taskset -c 0 python3 -B -m "$M.robust" "$step" "$OUT/$name" --release "$T/standalone"
        done
    done
)
taskset -c 0 python3 -B -m "$U.alias" collect "$T/alias-bin" "$OUT/alias"
taskset -c 0 python3 -B -m "$U.alias" check "$OUT/alias" "$T/alias-bin"
(
    cd "$T/src"
    taskset -c 0 python3 -B -m bench.applications.matched_mixed.alias collect "$T/mixed-bin" "$OUT/mixed"
    taskset -c 0 python3 -B -m bench.applications.matched_mixed.alias check "$OUT/mixed" "$T/mixed-bin"
)
```

## Mutex と比較する

[合成負荷](short.patch)では7人で3条件を処理率測定だけで検査する。
[STAMP](stamp.patch)では1起動に複数の条件をまとめ、
先に入力1・7人の3アプリで4ブロック、確認用に11条件で12ブロックを測る。
各条件の時間目標は150 ms。完全な処理単位を終えて検査するため、実際には長くなる場合がある。
ブロック内で同じ入力を比較し、起動順を入れ替える。
前回の選別を行ったときの4アプリと共有操作の全条件は再測定しない。

```bash
(
    cd "$T/src"
    candidate=pair-ro
    taskset -c 0 python3 -B -m "$M.short_mutex" collect "$OUT/short" \
        --release "$T/bin" --candidate "$candidate"
    taskset -c 0 python3 -B -m "$M.short_mutex" verify "$OUT/short" --release "$T/bin"
    for suite in pilot active; do
        dir="$OUT/$suite"
        mkdir -p "$dir/stamp-mutex"
        for layout in normal layout17 layout43; do
            raw="$OUT/raw-$suite-$layout"
            taskset -c 0 python3 -B -m "$M.stamp_mutex" collect "$raw" \
                --release "$T/bin/$layout" --candidate "$candidate" --suite "$suite"
            taskset -c 0 python3 -B -m "$M.stamp_mutex" verify "$raw" --release "$T/bin/$layout"
            cp "$raw/portable.json.gz" "$dir/stamp-mutex/$layout.json.gz"
            cp "$raw/summary.csv" "$dir/stamp-mutex/$layout.csv"
        done
        python3 -B -m "$M.eligibility" --data "$dir" --out "$dir/eligibility"
        python3 -B -m "$M.eligibility" --data "$dir"
    done
)
```

### 2条件の追試

[予定に追試を追加したツリー](recheck.patch)を最初の手順で `$T/recheck` に展開しておく。
コンパイルはやり直さず、主実験と同じ `$T/bin` を使う。
12ブロック、種25〜36で2条件を測る。条件ごとの比較は [別の12行](data/recheck/decision.csv)で判定する。

```bash
(
    cd "$T/recheck"
    dir="$OUT/recheck"
    mkdir -p "$dir/stamp-mutex"
    for layout in normal layout17 layout43; do
        raw="$OUT/raw-recheck-$layout"
        taskset -c 0 python3 -B -m "$M.stamp_mutex" collect "$raw" \
            --release "$T/bin/$layout" --candidate pair-ro --suite recheck
        taskset -c 0 python3 -B -m "$M.stamp_mutex" verify "$raw" --release "$T/bin/$layout"
        cp "$raw/portable.json.gz" "$dir/stamp-mutex/$layout.json.gz"
        cp "$raw/summary.csv" "$dir/stamp-mutex/$layout.csv"
    done
    python3 -B -m "$M.eligibility" --data "$dir" --out "$dir/eligibility"
    python3 -B -m "$M.eligibility" --data "$dir"
)
python3 -B -m "$U.check" --data "$OUT" --out "$OUT/decision.csv"
python3 -B -m "$U.check" --data "$OUT"
python3 -B -m "$U.check" --data "$OUT" --recheck --out "$OUT/recheck/decision.csv"
python3 -B -m "$U.check" --data "$OUT" --recheck
```

## コードの検査

`trial` の展開先で[開発手順](../../../AGENTS.md)の検査を行う。
追加の機能構成と、試験専用の [観測用バックエンド](pair-races.patch) を含めた検査は次のとおり。
通常のビルドでは有効にならない機能のため、既定構成のワークスペース試験と分けて確認する。

```bash
(
    cd "$T/src"
    cargo +stable test --locked -p stm-backends --features ss-ordered,version32,version64,version-groups
    cargo +stable test --locked -p stm-backends --no-default-features --features ss-ordered,version32
    cargo +stable test --locked -p stm-backends --features ss-reuse-match,version32,version64,version-groups
    cargo +stable test --locked -p stm-compiler --features version-groups
    cargo +stable test --locked -p stm --features macros,version-groups
    cargo +stable test --locked -p stm-bench --features first-study --bin stm-bench --example ss_search
    cargo +stable clippy --locked -p stm-bench --features first-study --bin stm-bench --example ss_search -- -D warnings
    for target in x86_64-unknown-none aarch64-unknown-none; do
        cargo +stable check --locked --target "$target" --no-default-features \
            -p stm-workloads -p stm-backends --features stm-backends/ss-ordered,stm-backends/version64
    done
)
sh "$Q/prepare.sh" model "$T/model"
(
    cd "$T/model"
    features=first-study-model,version32,version64,version-groups
    cargo +stable fmt --all -- --check
    cargo +stable clippy --locked -p stm-conformance --features "$features" --test opacity -- -D warnings
    cargo +stable test --locked -p stm-conformance --features "$features" \
        --test opacity -- first_study --skip exhaustive_
)
```

## 条件付き更新の追加実験

[別ビルドでの比較](conditional.md)では、展開後にコンパイラの判定を広げ、
観測用のツリーだけに追加の競合試験も適用する。主実験のビルドと測定先は使い回さない。

```bash
sh "$Q/prepare.sh" model "$T/conditional-model"
(
    cd "$T/conditional-model"
    export GIT_CEILING_DIRECTORIES="$T"
    git apply --no-index --whitespace=error - < "$Q/conditional.patch"
    git apply --no-index --whitespace=error - < "$Q/conditional-races.patch"
)
(
    cd "$T/conditional"
    cargo +stable test --locked -p stm-compiler --features version-groups
    cargo +stable test --locked -p stm-bench --features first-study --bin stm-bench --example ss_search
    cargo +stable clippy --locked -p stm-bench --features first-study --bin stm-bench --example ss_search -- -D warnings
    taskset -c "$CPUS" sh "$F/build.sh" "$T/conditional-bin"
    taskset -c "$CPUS" python3 -B -m "$M.release" updates "$T/conditional-bin"
)
(
    cd "$T/conditional-model"
    features=first-study-model,version32,version64,version-groups
    cargo +stable fmt --all -- --check
    cargo +stable clippy --locked -p stm-conformance --features "$features" --test opacity -- -D warnings
    cargo +stable test --locked -p stm-conformance --features "$features" \
        --test opacity -- first_study --skip exhaustive_
)
```

`conditional` でも [開発手順](../../../AGENTS.md)の検査と上記の2ターゲットの `ss-ordered` を確認する。
測定には次の4ブロックを使う。`--candidate pair-ro` はこのビルドで判定を広げた処理を指す。

```bash
(
    cd "$T/conditional"
    dir="$OUT/conditional"
    mkdir -p "$dir/stamp-mutex"
    for layout in normal layout17 layout43; do
        raw="$OUT/raw-conditional-$layout"
        taskset -c 0 python3 -B -m "$M.stamp_mutex" collect "$raw" \
            --release "$T/conditional-bin/$layout" --candidate pair-ro --suite pilot
        taskset -c 0 python3 -B -m "$M.stamp_mutex" verify "$raw" --release "$T/conditional-bin/$layout"
        cp "$raw/portable.json.gz" "$dir/stamp-mutex/$layout.json.gz"
        cp "$raw/summary.csv" "$dir/stamp-mutex/$layout.csv"
    done
    python3 -B -m "$M.eligibility" --data "$dir" --out "$dir/eligibility"
    python3 -B -m "$M.eligibility" --data "$dir"
)
python3 -B -m "$U.conditional" --data "$OUT" --out "$OUT/conditional/screen.csv"
python3 -B -m "$U.conditional" --data "$OUT"
```

### Intruder の確認と初読・書込みの切り分け

試走を通過した Intruder は、4条件の[確認用の実行順](focus.patch)、
入力1・7人での[処理を切り分ける実行順](isolate.patch)を別に展開した。
`focus` では単一 Mutex、2b、matched-ro、pair-ro、`isolate` では
単一 Mutex、matched-ro、split-ro、pair-ro を使う。
どちらも追加実験の実行ファイルを再利用し、12対の中では同じブロックの比を取る。
別々の組み合わせで測った結果を割って新しい比を作らない。

最後の [再投入の診断](protocol.md#再投入を含めた遅延の追加診断) に限って、
[ホスト計測器](request-meter.patch)を変えた別ビルドを使う。
[入力0・1の7人](request.patch)に絞り、新しい12対で比較する。
[検算](request.py)は全件計時の `latency.request` と従来の `latency.all` を区別する。
前者は初回の計時開始から再投入も含めた確定まで、後者は上限に達した呼出しも1件ずつ数える。

```bash
(
    cd "$T/request"
    cargo +stable fmt --all -- --check
    cargo +stable test --locked -p stm-bench --features first-study --bin stm-bench --example ss_search
    cargo +stable clippy --locked -p stm-bench --features first-study --bin stm-bench --example ss_search -- -D warnings
    taskset -c "$CPUS" sh "$F/build.sh" "$T/request-bin"
    taskset -c "$CPUS" python3 -B -m "$M.release" updates "$T/request-bin"
)
for suite in focus isolate request; do
    (
        cd "$T/$suite"
        bin="$T/conditional-bin"
        if [ "$suite" = request ]; then bin="$T/request-bin"; fi
        dir="$OUT/$suite"
        mkdir -p "$dir/stamp-mutex"
        for layout in normal layout17 layout43; do
            raw="$OUT/raw-$suite-$layout"
            taskset -c 0 python3 -B -m "$M.stamp_mutex" collect "$raw" \
                --release "$bin/$layout" --candidate pair-ro --suite "$suite"
            taskset -c 0 python3 -B -m "$M.stamp_mutex" verify "$raw" --release "$bin/$layout"
            cp "$raw/portable.json.gz" "$dir/stamp-mutex/$layout.json.gz"
            cp "$raw/summary.csv" "$dir/stamp-mutex/$layout.csv"
        done
        python3 -B -m "$M.eligibility" --data "$dir" --out "$dir/eligibility"
        python3 -B -m "$M.eligibility" --data "$dir"
    )
done
python3 -B -m "$U.followup" --data "$OUT" --out "$T/new-reports"
cp "$T/new-reports"/{calls,decision}.csv "$OUT/focus/"
cp "$T/new-reports/attribution.csv" "$OUT/isolate/"
python3 -B -m "$U.followup" --data "$OUT"
python3 -B -m "$U.request" --data "$OUT" --out "$OUT/request/requests.csv"
python3 -B -m "$U.request" --data "$OUT"
python3 -B -m "$U.resolution" --data "$OUT" --out "$OUT/resolution.csv"
python3 -B -m "$U.resolution" --data "$OUT"
```

[追試の検査スクリプト](followup.py)は3段階のリリースの一致を確認し、
[24行の判定表](data/focus/decision.csv)、[各処理の寄与](data/isolate/attribution.csv)と
[呼出しの診断表](data/focus/calls.csv)を作る。
診断表の `none` は個別の時計を読まない実行、`all` は全呼出しを測った別の実行。
`committed` は後者のうち確定した呼出しだけを数える。
`attempts_per_commit` は全試行数を確定した呼出し数で割った値で、上限到達の試行も分子に含む。
確定した呼出しの p99 の比較では同じブロックの比を求めてから中央値を取る。

[ヒストグラムの刻みの検査](resolution.py)は7人の Intruder を対象にする。
`median` は記録値の比の中央値。`lower` は各対で候補に有利、`upper` は不利に区間端を選んだときの
第3順位、中央値、第10順位を表す。比較したのは `focus`、`isolate`、`request` の全呼出しの p99 と
`request` の要求 p99 である。

### 配布ファイルに対応するソースの確認

2つの試走の予定とコンパイル設定がそろい、ソースと実行ファイルが別であることを
[追加実験の判定](conditional.py)で確認する。さらに、ビルドし直さずに、
展開した各ツリーから [ビルド時](../../../crates/stm-bench/build.rs) と同じ方法で
ソースとコード生成器のハッシュを計算できる。2つの試走と再投入の診断に対応する3ツリーで照合する。

```bash
for suite in pilot conditional request; do
    src="$T/$suite"
    if [ "$suite" = pilot ]; then src="$T/src"; fi
    (
        cd "$src"
        python3 -B - "$D/$suite/stamp-mutex" <<'PY'
import gzip, hashlib, sys
from pathlib import Path
from bench.stamp import paired
from bench.applications.records import decode, require, unseal
source = paired.source_digest()
h = hashlib.sha256()
def visit(path):
    for child in sorted(path.iterdir()):
        if child.is_dir() and not child.is_symlink():
            visit(child)
        elif child.is_file() and child.suffix == ".rs":
            h.update(str(child.relative_to("crates/stm-bench")).encode())
            h.update(child.read_bytes())
for name in ("stm-ir", "stm-compiler", "stm-macros"):
    visit(Path("crates/stm-bench/..") / name / "src")
for layout in ("normal", "layout17", "layout43"):
    p = Path(sys.argv[1]) / (layout + ".json.gz")
    b = unseal(decode(gzip.decompress(p.read_bytes())))["header"]["build"]
    require((b["source_sha256"], b["generator_sha256"]) == (source, h.hexdigest()), "wrong sources")
print(source, h.hexdigest())
PY
    )
done
```

3つのビルドを終えた場合、実際のアプリの取引に出力されるヒントも検査できる。
ビルド時と同じコンパイラのライブラリを使って、各取引のコードを生成する。
コンパイラの出力であり、機械語中の呼出し数や実行頻度ではない。

```bash
for stage in trial conditional request; do
    src="$T/src"
    bin="$T/bin"
    hints=trial
    if [ "$stage" != trial ]; then
        src="$T/$stage"
        bin="$T/$stage-bin"
        hints=conditional
    fi
    (
        set -- "$bin"/build/release/deps/libstm_compiler-*.rlib "$bin"/build/release/deps/libproc_macro2-*.rlib
        test "$#" = 2
        rustc +stable --edition 2024 -D warnings -L "dependency=$bin/build/release/deps" \
            --extern "stm_compiler=$1" --extern "proc_macro2=$2" \
            "$Q/verify_hints.rs" -o "$T/verify-$stage"
        "$T/verify-$stage" "$hints" "$src" > "$T/$stage-hints.csv"
        cmp "$T/$stage-hints.csv" "$D/$hints-hints.csv"
    )
done
```

### 実行関数のコードサイズ

3つのビルドで各取引のシンボルを照合する。再投入の診断では計測器以外を同じにしても、実行関数の大きさが変わることがある。
`-` は実行関数の独立したシンボルを検出できなかったことを示す。

```bash
(
    cd "$T/conditional"
    python3 -B - "$T/src" "$T/conditional" "$T/request" "$T/bin" "$T/conditional-bin" "$T/request-bin" <<'PY'
import subprocess, sys
from contextlib import chdir
from pathlib import Path
from bench.applications.first_read import release, design
from bench.applications.records import require
from bench.stamp import audit
print("stage layout app transaction", *design.ARMS["updates"])
for stage, src, directory in zip(("trial", "conditional", "request"), sys.argv[1:4], sys.argv[4:], strict=True):
    for layout in design.LAYOUTS:
        root = Path(directory) / layout
        with chdir(src):
            release.binding(root)
        binary = root / "bin/ordered/stm-bench"
        data = subprocess.check_output(["nm", "-nSC", "--defined-only", binary])
        apps = ("intruder", "labyrinth", "vacation")
        for app, tx in [(a, t) for a in apps for t in (*audit.LAYOUTS[a][-1], "stamp_reset")]:
            size, r, w, _ = audit.LAYOUTS[app]
            widths = []
            for arm in design.ARMS["updates"]:
                backend = audit.BACKENDS[-1].replace("History>", f"History{release.HISTORY[arm]}>")
                symbol = (f"<stm_bench::stamp::{app}::tx::{tx}::Call<{backend}, {size}, "
                          f"&stm::wait::NoWait>>::run::<{r}, {w}>").encode()
                found = [int(m[2], 16) for m in audit.NM.finditer(data) if m[3] == symbol]
                require(len(found) <= 1 and all(x > 0 for x in found), "invalid entry point")
                widths.append(found[0] if found else "-")
            print(stage, layout, app, tx, *widths)
PY
) > "$T/call-sizes.txt"
cmp "$T/call-sizes.txt" "$D/call-sizes.txt"
```
