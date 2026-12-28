# SS-STM の再読とループ先読みの測定

[結果を開く](../../../docs/reread_optimization.html) ｜ [設計と計算量](../../../plan/reread_optimization.md) ｜ [開発中の選別](screening.md) ｜ [判定条件](protocol.md) ｜ [前回の測定](../optimization/README.md)

選択的な再読、位置照合、ループ先読みをそれぞれ同一ソースの既定版と比較した。
全条件を完了したのは A/A と選択的な再読。位置照合の途中から開発中の候補を短時間で選別する方法に移った。
無線と配送の実行ファイルはビルド・採取ともに使わない。今回の実行 ID は `reread-01`。
新たな測定には未使用の名前を使う。リポジトリ直下で実行する。

その後に行った[組合せの比較](../combination/README.md)と
[`effect-stm` に採用した2bの測定](ordered/README.md)は別の実験である。
現行の `ss-ordered` を比較する場合は[採用版の再現手順](ordered/reproduction.md)を参照。

## 測定前に確認すること

Stable Rust、Python 3.11 以降、Linux x86-64、binutils、strace、GDB、C コンパイラを使う。
[HX90 の手順](../../hx90.md)に沿って CPU 0 を制御側、CPU 2、4、6、8、10、12、14 をワーカー側にし、
独立時計に HPET を使う。ランナーは OS の設定を変更しない。計時中はビルドや監視を同時に行わない。
実測・再開は同一ホスト、同じ起動と設定、Python、ソースとビルドに限定する。

## 開発中の選別を再現する

個別の候補を作る場合は既定版と候補だけをビルドする。次は案2の例。
`selective` は案1、`prefetch` は案3。各段階で結果を確認してから次に進む。
所要時間と診断を同じ実行に混在させない。

```sh
M=bench.applications.reread
D=results/position-new
v=position
python3 -B -m "$M.trial" build "$D" --candidate "$v"
taskset -c 0 python3 -B -m "$M.trial" loops "$D" "$D/micro" --candidate "$v"
python3 -B -m "$M.trial" replay "$D" "$D/micro"
```

合成負荷は5パターンと4サイズを6対ずつ。一致すべき戻り値、正しいログ操作数、各実行ファイル、
入力ソースとモデルを検査する。次の `main` は Labyrinth 入力1・セル別・7ワーカー、
`guard` は [過去に回帰した11条件](screening.md#調べる順序)。同じバイナリ同士を調べる場合は
`--candidate aa` を使い、保存先を別にする。1回でも中断した保存先を上書きしない。

```sh
taskset -c 0 python3 -B -u -m "$M.quick" run "$D" "$D/quick/$v-main" --candidate "$v" --stage main
python3 -B -m "$M.quick" replay "$D" "$D/quick/$v-main"
taskset -c 0 python3 -B -u -m "$M.quick" run "$D" "$D/quick/$v-guard" --candidate "$v" --stage guard
python3 -B -m "$M.quick" replay "$D" "$D/quick/$v-guard"
```

境界付近では別の保存先を指定し、短い取引だけの `--stage short --pairs 12`、
または STAMP の実行を150 ms から2秒に延ばす `--long` で再確認できる。
`--stage confirm --pairs 12 --long` は3aで再確認した K-means 1条件と短い取引2条件を測る。
開発用測定から全体の合否は出さない。新たな候補の正式な評価は探索用とは別に条件を固定し、
新しい A/A と A/B を採取する。

### 追加試作を隔離して試す

[2a](supplement/compact.patch) と [2b](supplement/ordered.patch) は `position`、
[3a](supplement/deferred.patch) は `prefetch` を使う。各パッチは単独で適用する。
当時の2bは `cursor - 1` を使う。現行の `ss-ordered` と区別し、
単独試作の再現には採用前のコミットを使う。
例では2aの別コピーを作り、同梱の診断モデルを使って合成負荷まで実行する。
参照元の Git リビジョンはビルドの識別に使う。計時中は別コピーを含めて他の測定を実行しない。

```sh
(
  set -eu
  work=$(mktemp -d)
  git archive bd2575055cd80296212a2f55c2787bf7563ef5cb | tar -xf - -C "$work"
  gitdir=$(git rev-parse --absolute-git-dir)
  D="$PWD/results/compact-new"
  cd "$work"
  git apply --no-index --whitespace=error bench/applications/reread/supplement/compact.patch
  export GIT_DIR="$gitdir" GIT_WORK_TREE="$work" GIT_OPTIONAL_LOCKS=0
  M=bench.applications.reread
  python3 -B -m "$M.trial" build "$D" --candidate position
  taskset -c 0 python3 -B -m "$M.trial" loops "$D" "$D/micro" --candidate position
  python3 -B -m "$M.trial" replay "$D" "$D/micro"
)
```

当時の2b では読取専用の合成負荷に加え、隔離コピーの `ordered_probe.rs` で予約に似た2周の SPI 操作を
昇順と逆順で検査した。時間は測らず、全セルの確定値、CAS と走査の項目数を確認する。
現行の[診断プログラム](ordered_probe.rs)は2周目だけを逆順にする場合も含み、出力列も異なる。
次は上の例でパッチを `ordered.patch`、保存先の末尾を `ordered-new` に変え、
その別コピー内でビルド後に実行する例。先頭行を除いた[出力表](supplement/ordered-probe.csv)と照合できる。

```sh
for v in baseline position
do
  L="target/ordered-new/$v/release/deps"
  set -- "$L"/libstm_backends-*.rlib "$L"/libstm_spi-*.rlib
  test "$#" = 2 || exit 1
  rustc +stable --edition 2024 -D warnings -C panic=abort -L "dependency=$L" \
    --extern "stm_backends=$1" --extern "stm_spi=$2" \
    bench/applications/reread/ordered_probe.rs -o "target/probe-$v" || exit 1
  "target/probe-$v" || exit 1
done
```

### 3a の同一バイナリ診断を再現する

上の隔離コピーの例で `compact.patch` の適用を次の2行に置き換える。
パッチは別のコピーで順に適用し、上の例と同様に Git の環境を設定する。

```sh
git apply --no-index --whitespace=error bench/applications/reread/supplement/deferred.patch
git apply --no-index --whitespace=error bench/applications/reread/supplement/within.patch
```

コピー内で次のコマンドを実行する。[専用ランナー](within.py)は、実行ごとに
`EFFECT_STM_DIAGNOSTIC_LOOP` を子プロセスに渡し、両側とも同一の先読み有効ビルドを使う。
採取時は前後にバイナリを照合し、計画・入力・時計・出力のモード・予約の計数を検査する。
本測定と分けて `diagnostic-loop` と記録する。両側の p99 の実値は ns。

```sh
M=bench.applications.reread
D=results/within-new
python3 -B -m "$M.trial" build "$D" --candidate prefetch
taskset -c 0 python3 -B -m "$M.within" run "$D" "$D/contrast"
python3 -B -m "$M.within" replay "$D" "$D/contrast"
```

このビルド例は既定版も作る。保存した診断では `build.release` を `prefetch` に限定した。
診断には右側のビルドに含まれる `stm-bench` だけが必要。
[結果と解釈の制約](screening.md#同じ実行ファイルでの追加診断)も参照。

## 全条件の比較に使ったビルドと事前検査

```sh
D=results/reread-new
M=bench.applications.reread
python3 -B -m unittest discover -s bench
taskset -c 0 python3 -B -m "$M.build" "$D"
python3 -B -m "$M.build" "$D" --verify
for v in selective position prefetch reread
do
  taskset -c 0,2,4,6,8,10,12,14 python3 -B bench/stamp/paired.py smoke \
    --candidate "$v" --left "$D/bin/baseline/stm-bench" --right "$D/bin/$v/stm-bench" || exit 1
done
```

`source.json` と `source.tar.gz` にビルド時のファイル、リビジョン、コンパイラと環境を記録する。
`reread.json` は計画、実行順、機能の組、制御ホストと Python を記録する。
5構成ごとに別のターゲットディレクトリを使い、同じ構成の `stm-bench` と `ss_search` を保存する。
前者で STAMP の実行時依存、シンボル、リンクマップ、逆アセンブリを検査し、後者でも実行時依存を検査する。
短縮試験では左右ごとに96条件と、版共有指定からセル別に戻る2条件、予約診断2条件を各1周実行する。

実際に使う4アプリ、短い取引と合成負荷の DSL に対し、[ホスト側の検査](sites.rs)で
取引別に生成コード上の読取箇所を照合できる。計測バイナリにはコンパイラをリンクしない。
下の例はビルド直後の既定版のホスト用ライブラリを使う。

```sh
L="target/$(basename "$D")/baseline/release/deps"
set -- "$L"/libstm_compiler-*.rlib
test "$#" = 1 || exit 1
rustc +stable --edition 2024 -D warnings -L "dependency=$L" --extern "stm_compiler=$1" \
  bench/applications/reread/sites.rs -o target/check-reread-sites
target/check-reread-sites
```

`selective` は `read_revisit`、`position` は位置を使う読取の箇所数。
評価時は `read_revisit_next`、2b の採用後はこれと `read_revisit_at` の合計を数える。
後者も選択的な再読の対象で、位置照合を使うかは別の機能で決まる。
どちらも `ss-reread` を有効にすると通常の `read` と同様に再読対象になる。
これは[生成時の箇所数](supplement/sites.csv)であり、実際の命中や総実行回数は診断で調べる。
短い取引は `stm_workloads::bank` が公開する [shared/bank.rs](../../../crates/stm-workloads/src/shared/bank.rs)
の取引で、専用の共有領域用コード生成を使う。

[実行ファイル中の配置](supplement/layout.csv)は、次の手順で計時外に照合できる。

```sh
python3 -B -m bench.applications.reread.layout "$D" --out "$D/call-layout.csv"
```

各 `Call::run` とセル別の `Store::run` のうち独立したシンボルがあるものについて、
先頭アドレス、64バイト単位の位置、バイト数、逆アセンブルした命令行の先頭語の列のハッシュを記録する。
空欄は独立したシンボルが見つからない箇所。ハッシュにはオペランド、呼出し先の処理、実行頻度を含めない。
一致していても実行コストが同じとは限らない。配置を統制した追加実験は行わず、採否には使わない。

## 先に合成負荷と資源を測る

```sh
taskset -c 0 python3 -B -m "$M.controls" "$D" --run
```

- [生成 DSL](../../../crates/stm-bench/examples/ss_search/loops.rs)に対し、
  単一走査・同順2周・間接参照2周・キー重複・最初の反復での打ち切りを比較する。
  読取は1周8、64、256、1,024語。各構成を各実行位置で2回ずつ測る。
  診断は計時外の1要求で行う。[独立の集計](controls.py)は実行順のセル番号から
  ログ内の位置と再検証数を計算し、値、計数、構成、実行数と照合する。
  `loops.csv` の `ns` は1要求の所要時間の中央値。`speed` は同じ反復の既定版時間÷候補時間の中央値。
  合成負荷の四分位を採否の区間には使わない。
- [資源の測り方](../optimization/README.md#ビルドと事前確認)に従い、
  `footprint.csv` に SPI 8条件、`generated.csv` に生成 DSL 4条件を記録する。
  生成 DSL の打ち切りは延長を含めるため最終反復まで進める。スタックは初期化から確定までの
  実際に触れた深さを2種類の塗りつぶしで調べた大きい方。アプリ全体の最大値を保証しない。
  `code.csv` は各実行ファイルの `.text` とファイル全体の寸法を区別する。

## A/A と A/B の収集・再開

```sh
taskset -c 0 python3 -B -u -m "$M.experiment" run "$D" --through selective
```

`methods.tar.gz` に採取・検査・判定スクリプトを保存し、合成負荷の記録とともに短い取引の
マニフェストに結び付ける。前回の実験から初回 A/A を取り込まない。
A/A 12対の全60条件を検査して `initial-aa.json` に先頭12対と必要対数を保存する。
1条件でも精度が不足した場合は全て24対に延長する。A/B は各比較で同じ対数を使う。
`--through aa`、`--through selective`、`--through position`、`--through prefetch` で段階を区切れる。
短い取引も STAMP も左右の順を反転する。成功割合と試行上限の差を含む採否は [protocol.md](protocol.md) に従う。

- 通常の中断では同じコマンドを再実行する。閉じた区間を検査し、未完了の取引ブロックや
  STAMP の区間の証跡を残してその区間全体を取り直す。時計検査の対象と保存量は
  [STAMP の対比較](../../stamp/README.md#再読索引の対比較)を参照。
  正しさの違反、設定の不一致、`fatal-` 記録や再試行不可の失敗があれば継続しない。
- `controls` は検証済みのスタック測定だけが完了している場合、合成負荷から再開できる。
  スタック測定の途中、合成負荷の途中、または STAMP の初回 `manifest.gz` ができる前に
  OS などの中断で止まった場合は記録を自動上書きしない。
  中断の原因、観測済みの値、環境証跡を確認し、正しさや設定の異常を否定できる場合に限り、
  未完了のブロック全体を `checks/` 以下の新しい退避先に移し、同じ条件で全体を再実行する。
  退避対象はそれぞれ `resources/` と `stack-environment*.json`、`loops/`、
  計測対がまだない `stamp/<比較名>/`。既に確定した標本や計画は置き換えない。
  原因を区別できない場合は新しい ID で開始する。

## オフラインでの再集計

以下は保存した実行ファイルと証跡がある場合に使う。再集計は保存時のホスト名と Python の識別情報を読み、
実測時の同一性を検査する。再集計を行う機械の名前や CPU 配置には依存しない。
保存した Linux x86-64 の実行ファイルが動き、`size` が利用できる環境を使う。
実測時のコードから変更した後は、先に保存したソースと手順を別のディレクトリで展開する。

```sh
D=results/reread-01
M=bench.applications.reread
work=$(mktemp -d)
ln -s "$PWD/results" "$work/results"
tar -xzf "$D/source.tar.gz" -C "$work"
tar -xzf "$D/methods.tar.gz" -C "$work"
(
  cd "$work" || exit 1
  unset PYTHONPATH
  python3 -B -m "$M.build" "$D" --verify &&
    python3 -B -m "$M.experiment" replay "$D" --through selective --out replay
) || exit 1
for file in bench/applications/reread/data/*.csv bench/applications/reread/data/summary.json
do
  cmp "$file" "$work/replay/$(basename "$file")" || exit 1
done
```

`--out` には未作成のパスを指定する。`artifacts.csv` にソース・計画・各実行ファイルのハッシュ、
`stages.csv` に件数、`environment.csv` に環境と区間境界の累積値の差を保存する。
`precision-12.csv` は初回精度、`decisions.csv` は条件別判定、`verdict.csv` は全体判定。
`short.csv` と `stamp.csv` の `*_median` は比または差の中央値、`*_low` と `*_high` は順位区間。
左右別の値の中央値から比を作り直すと値が異なる場合がある。
`reserve.csv` は Labyrinth 入力1・7ワーカーの事前診断1周で、成功した予約の格子語数分布と、
競合・経路再探索を含む予約処理の累計を保存する。

### 途中集計と開発用の再生

次はリポジトリ直下から、当時の集計コードと実行ディレクトリを使う手順。
採用前の記録に `ss-ordered` の有無を示す列がないため、採用前のコミットを展開する。
位置照合の正式な完了記録は作成しない。
`partial` は STAMP の先頭12対と短い取引24対を検査する。`screen_results` は各実行を再生し、
試作パッチを一時領域に適用してソースとモデルを照合し、合成負荷の元記録から CSV を復元する。
候補固有のモデル自体の再計算は上記の隔離コピー内で `trial replay` を使う。

```sh
(
  set -eu
  D=results/reread-01
  M=bench.applications.reread
  work=$(mktemp -d)
  git archive bd2575055cd80296212a2f55c2787bf7563ef5cb | tar -xf - -C "$work"
  ln -s "$PWD/results" "$work/results"
  cd "$work"
  unset PYTHONPATH
  python3 -B -m "$M.partial" "$D" --out "$work/prefix"
  python3 -B -m "$M.screen_results" "$D" --out "$work/screen"
  python3 -B -m "$M.within" replay "$D/dev/within" "$D/dev/within/contrast"
  for file in "$work"/prefix/*; do cmp "$file" "bench/applications/reread/supplement/$(basename "$file")"; done
  for file in "$work"/screen/*; do cmp "$file" "bench/applications/reread/supplement/screen/$(basename "$file")"; done
  python3 -B -m "$M.evidence" "$D" --verify
  sha256sum -c --quiet results/reread-01-SHA256SUMS
)
```

公開表だけからもレポートを復元できる。こちらには計測マシンも生の記録も不要。

```sh
python3 -B -m bench.applications.reread.report --out docs/reread_optimization.html
python3 -B -m unittest bench.applications.reread.test_report
```
