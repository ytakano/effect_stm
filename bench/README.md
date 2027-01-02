# 評価計画、短縮スイートと G05

## STAMP の評価

[論文用の8アプリ最大規模評価](paper/README.md)は、固定入力の全処理を1反復とし、予熱を含む13,104周を実行する。
[測定仕様](../plan/archive/paper_eval.md)と[日本語原稿](../paper/ja/)を参照。

[STAMP 4アプリの本実験](stamp/README.md)は別の予定表を使用する。
`bench/stamp/run.sh plan` で回数と時間を確認できる。[実施条件](../plan/archive/experiment_schedule.md)と
[時計検査](../plan/archive/benchmark_clock.md)を参照。以下は従来の実験の再現手順。

## 既存の比較と短縮試験

[SS-STM と要求委譲](ss-stm/README.md)では集中増分・送金・読取混在・負荷切替・複数セル更新について、
直接実行と単一・複数キーの受付を比較する。既存の短縮設定と本測定から独立したホスト用の実行例を使う。

I19・I20 の[計時の比較と検査](evaluation/clock.md)には `stm-bench controlled clock` を使う。
現行の I19（STM 7方式と Mutex 2方式）は
[専用の CLI と短縮設定](evaluation/README.md)で実行する。
[空き管理の最大40構成の代表測定と区画増減](../plan/archive/pool_evaluation.md)には
[Pool 専用の CLI と短縮手順](evaluation/pool.md)を使う。
[生成コードと手書き Rust の比較](evaluation/codegen.md)は `stm-bench codegen` で実行する。
[M6-3c の資源計測](evaluation/resources/README.md)は別ビルドで型サイズ、コード・静的領域、
スタック高水位を取得する。[通常起動での検証結果](../docs/validation/resources.md)も参照。
[固定長と区画版の比較・メモリ順序の比較](evaluation/comparison.md)は
[専用の候補ビルド](evaluation/variants.md)を使い、`stm-bench segment` と `stm-bench ordering` で実行する。
以下で「本測定」と呼ぶ `full = true` の手順は
従来の固定9負荷の保存・再生用であり、主評価の完了判定には使わない。

主評価では[ワーカー専用の記録領域](../plan/archive/controlled_evaluation.md#計測中のデータ記録)を事前に確保して常駐させる。
1 測定ごとに全ワーカーの完了後、メモリ上で検査して[集計値と検査結果](../plan/archive/controlled_evaluation.md#測定ごとの保存内容)を保存する。
遅延は整数 ns ごとの度数を残す。入力列と要求別の記録は異常時だけ書き出し、保存と次の測定を重ねない。

## 短縮スイートと G05

[I18 のコンテナ比較](containers/README.md)では通常起動で基本3方式と単一・分割 Mutex を測定する。
短縮スイートも通常起動で実行できる。M6 の本測定に向けた [HX90 の専用起動・CPU設定・環境記録](hx90.md) は別手順とする。
短縮スイートは既定で起動元の許可 CPU からワーカーを選ぶ。制御用 CPU だけに固定したシェルでは[明示配置](#実行予定表と明示配置)を使う。

| 設定 | 目的と対象 | 期待行数 |
|---|---|---:|
| [smoke.toml](smoke.toml) | 既存の回帰試験。Global Lock、TL2、NOrec | 120 |
| [smoke-seven.toml](smoke-seven.toml) | 同じ条件で DCTL、DCOTL、2PLSF、Multiverse を加えた比較 | 280 |
| [smoke-extended.toml](smoke-extended.toml) | 拡張4負荷。Global Lock、TL2、NOrec | 96 |

標準2設定は `backends` と、7方式で必要な `writer_id_bits` が異なる。両方で `read8`、`private-inc`、`hot-inc`、`transfer`、`mixed` を使う。
拡張4負荷は `bit-flip`、`ring`、`array-sum8`、`list8`。容量 N/R/W は標準が1024/16/8、拡張が1024/17/8。
各負荷にワーカー数1・2、試行上限1・8、seed 11・29 を組み合わせ、標準40組、拡張32組を作る。
1組に全対象方式が1行ずつ入り、各行はワーカーあたり1,000要求。命令予算256は
使用する AOT 取引のすべてで最長経路の上限以上になる。
短縮試験は正しさと比較手順の検査に使う。3方式の予定表と保存上限は固定9負荷に適用する。

## 版幅の選択

短縮試験と本測定の基準は64ビット。通常の `smoke*.toml` と対応する `*-64.toml` は同じ設定を使う。
32ビットの[標準3方式](smoke-32.toml)、[7方式](smoke-seven-32.toml)、
[拡張4負荷](smoke-extended-32.toml)を測る場合は `--features version32` で両幅を組み込む。
G05 では `collect` と `approve` の両方に `--version32` を指定する。
方式名は共通で、`version_bits` と診断の有無から実行型を決める。両幅を比較するときは
[専用の G05 手順と資源記録](../docs/user/advanced/version_width.md)に従う。

`build.version64` と `build.version32` はビルドの対応、`config.version_bits` は選択幅を表す。64ビット設定の実行 ID は
`v64-` で始まる。`schedule.backends` に実行型の `measured_id`、適用した幅 `backend_version_bits`、
ストア・セル・作業領域・試行のサイズと整列を保存する。Global Lock の適用幅は `null`。

DCTL・DCOTL の一方でも選ぶ場合は TOML に `writer_id_bits` を指定する。
版32では32、版64では64を指定し、実行型と違う値や指定漏れは測定前に拒否する。
ほかの方式だけを選ぶ TOML では省略する。実行 ID には DCTL・DCOTL の場合に限り
`w32-` または `w64-` を負荷名の直前に付ける。
例は `v64-w64-read8-1-11-1-dctl-bounded`。予定表、測定行、ワーカー詳細と集計表の
`writer_id_bits` は当該2方式で実際の幅、それ以外は JSON の `null` または CSV の `NA` とする。
[版幅比較](version_width.py)では、この2方式は版幅と書き手 ID 幅が同時に変わる。
書き手 ID 幅だけの効果は[専用の比較](exhaustion/README.md)で検査する。

`stm-bench writer-id-bits` でビルド内の対象方式と書き手 ID 幅を確認できる。
固定9負荷の診断版は対象方式がないので `{}` になる。G05 の承認記録にこの対応表を含め、
再生時も実行型と照合する。旧形式の再検査には測定当時のバイナリと証跡を使う。
旧記録の `VersionExhausted` を再分類しない。新形式では `VersionExhausted`、
`WriterIdExhausted` のどちらも測定失敗として扱う。

## 実行予定表と明示配置

[full.toml](full.toml) は標準5負荷、[full-extended.toml](full-extended.toml) は拡張4負荷で、どちらも3方式、各ワーカー10万要求、seed 1〜12 を使う。
本測定の準備では、対象の release バイナリでモードごとに新しい予定表を作る。
以下は計画とその検査だけを行う。通常起動でも実行できる。
`lscpu -e=CPU,CORE,SOCKET,NODE,ONLINE` と実効 cpuset を確認し、`CONTROL` に制御用の論理 CPU 番号を、
`WORKERS` に測定用として確保した全物理コアから1本ずつ選んだ論理 CPU 番号を使用順にカンマで区切って設定する。

```sh
set -eu
cargo +stable build --locked --release -p stm-bench
cargo +stable build --locked --release -p stm-bench --features diagnostic --target-dir target/diagnostic
stamp="$(date +%Y%m%d-%H%M%S)-$$"
root="results/full-$stamp"
mkdir -p "$root"
for suite in full full-extended
do
  for mode in throughput latency diagnostic
  do
    bin=target/release/stm-bench
    if [ "$mode" = diagnostic ]; then bin=target/diagnostic/release/stm-bench; fi
    plan="$root/plan-$suite-$mode"
    "$bin" plan --config "bench/$suite.toml" --mode "$mode" --out "$plan" \
      --budget-root "$root" --control-cpu "${CONTROL:?}" --worker-cpus "${WORKERS:?}"
    "$bin" verify-plan "$plan"
  done
done
target/release/stm-bench budget "$root"
```

- `plan` は OS・起動時の affinity・制御と測定の CPU 番号・パッケージとコア・型番・SMT 状態と兄弟 CPU・NUMA ノード・周波数の標本・キャッシュライン幅を記録する。
  CPU 型の判定には、取得できる場合は core_type、cpu_capacity、Intel のハイブリッド用 PMU の CPU 集合も使う。
  判定に必要な機種固有情報を OS が公開しない場合は、事前に同種のコアだけを選ぶ。
  明示指定時は起動元の affinity が狭くても、カーネルが許す範囲で各 CPU に固定できるか試す。
  制御用も含めて同じ物理コアを複数回指定できない。制御と各ワーカーの実行前に単一 CPU の affinity と現在の CPU を照合する。
- 測定用物理コア数と32の小さい方を P とする。並列度は1から P までの2の累乗と P、診断では1と P の重複を除き、常に同じ CPU 列の先頭から使う。
  並列度の種類数を処理率・遅延で p、診断で d とすると、各予定表は標準が `360p`・`360d` 行、拡張が `288p`・`288d` 行。
  P=7 なら処理率と遅延は標準各1,440行・拡張各1,152行、診断は標準720行・拡張576行になる。各負荷・並列度について seed 1〜6 に設定上の方式順の辞書式6順列を割り当て、上限1、8 の順に実行する。
  seed 7〜12 では同じ順列で上限8、1 の順に実行する。
- `config.toml` の SHA-256、解決済み `config`、`mode`、対象 ELF の SHA-256 とビルド条件を `manifest.json` に保存する。
  `schedule.rows` は全実行 ID の順序付き配列、`schedule.inputs` は生成・検査済みの入力ファイル名から[圧縮前後の記録](#保存形式と再生)への対応。
  予定表作成時は入力を1組ずつ生成・圧縮し、ファイル本体は保存しない。
  [6設定の保存上限と見積もり](#6設定の保存上限と見積もり)で既存の証跡を含めて合算する。
- `verify-plan` は同じバイナリで保存済みの設定から入力と実行予定を再生成する。実行時は `run --plan DIR --out NEW` で再検査し、
  CPU 配置と環境も確認する。周波数の標本は取り直す。本測定設定は予定表を経由する。通常ビルドは `throughput` と `latency`、診断ビルドは `diagnostic` 専用とする。
  配置や設定の取り違え、予定表の変更を検出したら元の出力を残し、新しいディレクトリに予定表を作り直す。

通常起動時に予定表からの実行を確認するには、次のように短縮設定を使う。
`--control-cpu` と `--worker-cpus` の組を省略すると、起動元の許可 CPU を昇順にたどり、CPU 型とキャッシュライン幅が同じ物理コアが最初に必要数そろった組を使う。
余りがあれば、その中で番号が最小の論理 CPU を制御用に割り当てる。

```sh
bin=target/release/stm-bench
plan="results/plan-smoke-$stamp"
out="results/replayed-smoke-$stamp"
"$bin" plan --config bench/smoke.toml --out "$plan"
"$bin" verify-plan "$plan"
"$bin" run --plan "$plan" --out "$out"
"$bin" verify "$out"
"$bin" summarize "$out"
```

### 本測定の事前検査

`full = true` の `run --plan` は毎回、結果ディレクトリの作成とウォームアップの前に
事前検査を行う。`plan` と `verify-plan` は G05 未承認でも使える。未承認の予定表は承認後に作り直す。
短縮設定も、[証跡の収集と判定](#証跡の収集と判定)を済ませてから次のように同じ検査を試せる。
通常の短縮試験は `--preflight` を省略すると従来どおり未承認でも実行できる。
`--preflight` は単独のフラグとして使う。`--out` などの値が欠けてこのフラグが続く場合は実行を拒否する。

```sh
set -eu
root="results/preflight-$(date +%Y%m%d-%H%M%S)-$$"
mkdir -p "$root"
bin=target/release/stm-bench
"$bin" plan --config bench/smoke.toml --budget-root "$root" --out "$root/plan"
"$bin" verify-plan "$root/plan"
"$bin" preflight "$root/plan"
"$bin" run --plan "$root/plan" --out "$root/raw" --preflight
"$bin" verify "$root/raw"
```

- `preflight DIR` は測定も結果保存も行わず、指定した予定表だけを検査する。
  実行時は改めて検査し、出力先も確認する。いずれも[共通の保存ルート](#6設定の保存上限と見積もり)が必要。
  6設定では同じルートに予定表をすべて作り、それぞれ対応するバイナリで検査する。
- ルートの排他ロックを保持して、保存済みの設定、ビルド、生成器、入力と予定順、CPU 配置と環境を照合する。
  周波数の標本は更新する。未完の他の予定表を含む残予算と空き容量も検査する。
  専用起動や周波数設定などの[実機確認](hx90.md)は別に行う。
- 予定表の `g05.result` が `pass` で、隣接する `stm-bench.<SHA-256>.g05.json`、
  証跡の `g05.json`、予定表の承認内容が一致することを求める。証跡7ファイルの SHA-256 と `hashes.json` の記載、
  `review.md` の本文、実行中の ELF の SHA-256、Cargo の release 条件と feature を照合する。
  承認後は実行ファイルを `target/release/stm-bench`、診断版なら `target/diagnostic/release/stm-bench` の
  元の絶対パスに残す。証跡も承認時のパスに残し、レビュー本文は証跡内の `review.md` に置く。
  承認記録、`hashes.json`、`artifact.json`、`review.md` は各4 MiB 以内とする。
  証跡7ファイルはハッシュ計算前に通常ファイルか確認し、その合計だけで20 GB を超える場合も拒否する。
  ファイルの照合は取り違えを検出するためのもので、署名認証やレビューの自動判定は行わない。

## 6設定の保存上限と見積もり

Linux のローカルファイルシステムで、1回の測定に1つの専用ディレクトリを使う。
標準・拡張各3モードに同じ `--budget-root ROOT` を指定する。本測定用の `plan` では必須。
通常の短縮試験は共通枠の外で従来のコマンドを使える。枠内で短縮試験を行う例を示す。

```sh
set -eu
root="results/check-budget-$(date +%Y%m%d-%H%M%S)-$$"
mkdir -p "$root"
bin=target/release/stm-bench
"$bin" plan --config bench/smoke.toml --out "$root/plan" --budget-root "$root"
"$bin" verify-plan "$root/plan"
"$bin" budget "$root"
"$bin" run --plan "$root/plan" --out "$root/raw"
"$bin" verify "$root/raw"
"$bin" summarize "$root/raw"
"$bin" summarize "$root/raw" --out "$root/tables"
"$bin" budget "$root"
```

最初の予定表作成時に `.stm-budget` を作る。設定から直接実行する短縮試験にも
`run --config ... --budget-root ROOT` を使える。以降のコマンドは `manifest.json` の `budget` にある
絶対パスを使う。予定表、結果、再集計先はルート下で別々の新しいディレクトリにする。
同じ測定の途中でルートや実行ファイルの場所を変えない。予算なしの書込み、ルートの入れ子、
シンボリックリンク、配下の複数リンクのファイル、別デバイス、特殊ファイルを拒否する。
`manifest.json` と `.stm-budget` は CLI の管理用に空けておく。`manifest.json` と `config.toml` は
生成・読込みとも各128 MiB 以内の通常ファイルに限る。`--config` の指定には通常ファイルを指すリンクも使える。

- `budget ROOT` の JSON には全予定表の `plans`、合計 `estimated_bytes`、処理時間 `wall_us`、
  未完予定の合計 `pending_bytes`、使用済みの `used_bytes`、現在の空き `free_bytes` がある。
  `projected_bytes = used_bytes + pending_bytes + failure_reserve_bytes` が20,000,000,000バイトを超えるか、
  今後必要な分が空きを超えると非ゼロ終了する。6設定すべての予定表があることも確認する。
- 使用済みは通常ファイルの論理長の合計。ディレクトリやブロックの端数などはファイルシステムの空きに反映される。
  [G05](#証跡の収集と判定)の収集・承認は先に済ませる。ルート内にある証跡、環境記録なども数える。
  外部にある実行ファイル、承認済みなら隣の承認記録と証跡ディレクトリ全体も予定表・結果からたどり、
  同一パスを一度だけ数える。`external_bytes` はその内数。別の場所にコピーしたものは両方を数える。
- 最初の予定表を作り終えるまでは同じディレクトリとその親子ディレクトリで別のコマンドを並行実行しない。
  初期化中の別ルート作成や未登録の書込みは共通の排他対象にならない。
  同じルートを使うコマンドは CPU 配置の検査・入力生成に入る前にルートを排他ロックする。
  同時実行は待たずに失敗する。
  一時ファイルや中断分、取り直し分も残ったまま計上する。実行成功時の `complete` には結果の manifest の
  SHA-256 を保存する。予定の識別子と完了印が一致すれば、以後その予定の見込みを使用済みに重ねない。
  再実行時はその分を改めて見積もる。完了印は容量の計算用で、データの採否は必ず `verify` で判定する。
  ルートの準備・証跡の作成中や測定中に、別の操作でファイルを変更しない。ロックは協調的で、
  CLI 外の書込みや生成途中のリンクの差し替えは防げない。
- 開始前に他の未完予定を含めて残予算と空きを確認する。集計時は先に同じ3表を出力せずに整形し、
  既存の表と一時ファイルが共存する分を含めて検査する。書込みごとに残予算と `fstatvfs` の
  利用可能バイト数を検査し、`failure.txt` 用に4,096バイトを残す。実際のディスク障害や他の利用者による
  空きの急減時には失敗理由を保存できない場合がある。入力と詳細は `.tmp` から改名して確定し、
  詳細が確定した後にだけ行を追記する。中断で残った一時ファイルは採用しない。

### 容量と時間の換算方法

[校正値](../crates/stm-bench/src/estimate.rs) は `cb5d225` の release 版を通常起動で使った短縮試験による。
`smoke` と `smoke-extended` の各負荷を1つずつ、各モード・並列度を1つずつに絞り、
3方式・両試行上限、各ワーカー1万要求、seed 1 で予定表から実行した。
処理率・遅延は1・2・4・7、診断は1・7ワーカーの計90条件、540行。入力と詳細は
1,913,852,979 バイトから 61,750,155 バイトになり、別プロセスで順に実行した
`plan`、`verify-plan`、`run`、`verify`、`summarize` 2回の壁時間は合計63.166秒だった。

各予定表の `schedule.estimates` に負荷・モード・並列度別の内訳を保存する。入力は全 seed の圧縮後の実長。
詳細と時間は同じ負荷・モードで最も近いワーカー数の校正値を、全行の要求数の比で換算する。
各行に設定・実行記録・集計・再集計などの固定費128 KiB、圧縮後の入力と詳細の合計に対し
復旧用に25%を上乗せする。`schedule.estimated_bytes` はこれらの合計。
設定と manifest がこの固定費の合計を超えるときは、`budget` と実行前検査で差額
`header_extra_bytes` も加える。実行時に更新される CPU 周波数の欄には各20桁分を見込む。
P=7 の6予定表では入力 1,176,021,881 バイト、詳細 6,225,060,000 バイト、固定費 849,346,560 バイト、
復旧余裕 1,850,270,496 バイトで **計 10,100,698,937 バイト、約126分**。これに既存ファイル・証跡・
実行ファイル・失敗用予約を加える。圧縮率・競合・環境によって変わる試算であり、上限は実際の書込みで守る。
校正時間には後から追加した容量検査、ビルド、G05、異常時の再測定は含まない。

所要時間はプロセス起動や配置検査などの固定時間も要求数に比例させるため、校正条件から離れると
過小・過大の両方向にずれる。通常起動の100要求の遅延試験では、標準は換算0.129秒に対して実測3.073秒、
拡張は換算0.102秒に対して実測2.484秒だった。P=7 の本測定用6予定表の作成・検査だけを比べると、
校正の同じ2工程を120倍した約295秒に対して実測88.36秒だった。専用起動での予備試験で再確認する。

## 方式ごとの計測条件

NOrec は読取ごとに再検証1回、更新時に再検証1回と強い CAS 2回を上限とする。
標準負荷の処理率・遅延は全7方式の通常型を使える。拡張負荷と診断の対象は Global Lock、TL2、NOrec。

Global Lock は解放状態から始めるため最初の強い CAS は必ず成功する。
全負荷で最初の操作はコミットできる。初期128件の `ring` でも挿入・取出しのどちらも可能である。
このため、全ワーカーの成功数の合計が0の行は検査で拒否し、同じ組の全方式を集計から除外する。
個別のワーカーや操作の成功数が0になることは許す。

[DCTL](../crates/stm-backends/README.md#dctl) は `dctl-bounded`、
[DCOTL](../crates/stm-backends/README.md#dcotl) は `dcotl-bounded` で選択する。
計測用のワーカーごとに開始ゲートの手前で作業領域を用意し、ID 発行を試みる。
未割当の場合は計測中の `begin` で発行を試みる。
`private-inc` の配置検査では値から書き手兼ロック語までの間に版がある。
同じワーカーは同一版で連続更新できるが、別のワーカーへの交代では
読取競合による時計の更新があり得る。試行上限1の競合も記録に含める。
DCOTL は未読セルの上書きを許すが、標準5負荷の更新はいずれも更新先を先に読む。
ロック取得後の検証で検出した競合は `Validation` に数える。

[2PLSF](../crates/stm-backends/README.md#2plsf) の ID は `2plsf-bounded`。
作業領域の準備は計測前に済ませ、試行ごとの参加枠の確保と解放は計測に含める。
全ワーカーが使う参加枠の管理語があるため、並列時は `read8` と `private-inc` でも
開始時の競合があり得る。読者同士は同じセルを同時に読める。
共有の更新先がある負荷では読取時と書込ロック取得時の競合も認める。
通常の計測には優先順位の割当回数や待機時間の収集を加えない。

[Multiverse](../crates/stm-backends/README.md#multiverse) の ID は `multiverse-bounded`。
初回は単一版を使い、競合後は同じワーカーの次の試行を多版で始める。
作業領域を再利用するため、最後の試行の競合は次の要求の経路にも影響する。
`read8` だけを実行する負荷では、初期状態から更新がないため切替は起きない。
`private-inc` では各セルの現在値から旧版領域の末尾までが他のワーカーのセルと
キャッシュラインを共有しないことを確認する。更新の公開には共通のシーケンス番号を使い、
別のセルへの更新でも競合し得る。通常の計測では履歴探索の走査件数を記録しない。

## 証跡の収集と判定

Linux で、ルートから実行する。Stable Rust の標準 release プロファイルを使う。
G05 の収集には Python 3.11 以上、cargo-expand、LLD 形式のリンクマップ、
Rust 名を復元できる GNU nm と objdump を使う。
別の Cargo 設定でプロファイルやリンカーを上書きしない。
`CARGO_TARGET_DIR`、`CARGO_BUILD_TARGET` などの出力先・対象や `CARGO_PROFILE_RELEASE_*` の上書きを外す。
収集と承認には同じ HEAD、ELF、リンクマップが必要。G05 ツールの試験は `python3 -B -m unittest bench.test_g05`。
`build.rs` は Git の HEAD、rustc -vV、ターゲット、CPU 機能と rustflags、
最適化レベル、LTO と codegen-units の環境指定または標準値を記録する。

```sh
set -eu
stamp="$(date +%Y%m%d-%H%M%S)-$$"
audit="results/g05-$stamp"
diag="results/g05-diagnostic-$stamp"
python3 bench/g05.py collect "$audit"
python3 bench/g05.py collect "$diag" --diagnostic
sha256sum "$audit/stm-bench" "$diag/stm-bench"
rg 'measure::execute|(bank|bits|ring|loops|nodes)::.*Call|AttemptState|::(begin|read|write|commit)' "$audit/symbols.txt"
rg 'const M:|run_inner|tick|Attempt::|const K' "$audit/expanded.rs"
```

`collect` は `cargo +stable build --locked --release -p stm-bench` の出力を JSON で受け取る。
診断用は `--features diagnostic --target-dir target/diagnostic` を加え、ELF とマップの場所は `target/diagnostic/release/` となる。
通常ビルドでは Cargo が今回示した実行ファイルが `target/release/stm-bench` と異なれば収集を中止する。
一致した場合は `artifact.json`、実行ファイルと
同じリンクで出力した `target/release/stm-bench.map` を保存する。
`execute`、`execute_bit_flip`、`execute_ring`、`execute_array_sum8`、`execute_list8` の各単相化について ELF とマップのアドレスとサイズを照合する。
LLD のシンボル名に付くことがある ` (.llvm.数字列)` は、GNU nm と照合する際だけ除く。
正規化後の重複は拒否し、SHA-256 は接尾辞を含む元ファイルで計算する。
マップだけを削除した場合などに対応が取れなければ、
`touch crates/stm-bench/src/main.rs` で再リンクを促し、新しい保存先で収集し直す。

判定者は次の点を確認し、対象のシンボル名、アドレス範囲、分岐先と根拠を
通常版は `$audit/review.md`、診断版は `$diag/review.md` に別々に書き、それぞれの ELF の SHA-256（16進64桁）を必ず含める。
診断版でも上の調査コマンドの `$audit` を `$diag` に替えて確認する。重大な疑義があれば承認せず調査する。

1. `tree.txt` の通常依存、`link.map` の入力、`symbols.txt`、`disassembly.txt` に
   参照実装、コンパイラや TIR 実行器が入っていないことを確認する。
2. `expanded.rs` の increment、transfer、read8、bit_flip、enqueue、dequeue、sum8、contains8、swap_front の `run`、`request`、`run_inner`、`body`
   を追う。ring と list8 の4取引は `// stm-workloads::shared::measured` 以降の計測用の展開も照合する。
   受付確認を通った `run` は `request` を呼び、命令予算が K 以上なら `run_inner::<R,W,false>`、
   未満なら `run_inner::<R,W,true>` に進む。`run_metered` は受付確認後に直接 `true` の経路を呼ぶ。
   手書き比較では `run_handwritten` から `request_handwritten` を経て、K 以上の場合だけ
   `run_inner_handwritten::<R,W,false>` に進み、未満では生成版と同じ経路を使うことを確かめる。静的経路は
   [Tx::tick](../crates/stm/src/containers/mod.rs) の定数条件 `M=false` で残量検査を除去できる。
3. `disassembly.txt` で各方式の `stm_bench::measure::execute` と同モジュールの `execute_bit_flip`、`execute_ring`、`execute_array_sum8`、`execute_list8` から、
   インライン化された箇所と呼出先の両方を調べる。入力の取引種別の選択と
   再試行の分岐を特定し、生成本体に TIR の命令ディスパッチがないこと、
   静的予算経路に命令ごとの減算・検査がないことを確認する。
   低予算用の分岐も残っていれば、K と入口の比較から両経路を区別する。
   読書き、CAS、間接呼出の対象、関数サイズ、スタックフレームも記録する。

通常版は標準7方式の処理率・遅延の14経路と、bit-flip・ring・array-sum8・list8 各3方式の各6経路の計38経路で、
`LATENCY=false` の要求ループに時計読取がないことと、`LATENCY=true` の時刻取得位置を確認する。
診断版は標準・bit-flip・ring・array-sum8・list8 各3方式の計15経路で `Measured`、カウンタ・保持時間の取得箇所を追う。
`private-inc` と `hot-inc` は同じ `increment`、
`mixed` は `read8` と `transfer` を使う。コンパイラが複数の方式で同一の関数を共有する場合は、
同じアドレスに対応するシンボルと各呼出元の両方を確認する。

## 承認したバイナリでの短縮試験

確認が完了したら、同じシェルで次を実行する。設定ごとに新しい出力先を使う。

```sh
python3 bench/g05.py approve "$audit" "$audit/review.md"
python3 bench/g05.py approve "$diag" "$diag/review.md" --diagnostic
for suite in smoke smoke-seven smoke-extended
do
  out="results/$suite-$stamp"
  target/release/stm-bench run --config "bench/$suite.toml" --out "$out"
  target/release/stm-bench verify "$out"
  target/release/stm-bench summarize "$out"
  wc -l "$out/runs.jsonl"
done
diff -r "results/smoke-$stamp/inputs" "results/smoke-seven-$stamp/inputs"
sha256sum "$audit/stm-bench" target/release/stm-bench
```

3設定で `0 excluded groups`、行数は順に120・280・96、標準2設定の入力20ファイルに差がないことを確認する。
各行の生成条件・ビルド・プログラム・入力ハッシュは `verify` が再計算した期待値と照合する。
並行実行の成功数や競合数は実際の要求結果から方式ごとに検査する。
性能の大小や方式間の成功数の一致は合否に使わない。

承認時には保存した証跡と現行バイナリの SHA-256 を再照合する。
`run` は実行中の ELF の SHA-256 に対応する承認記録を隣から読み、
`manifest.json` の `g05` に保存する。未承認の試行では `null` になる。
3設定の `manifest.json` で `g05.result` が `pass` であり、`g05.binary_sha256`、
`g05.hashes["stm-bench"]`、`build.binary_sha256` が上の SHA-256 と一致することを確認する。
`run --plan` は起動時に隣の承認記録を読み直す。予定作成後に承認記録が追加・変更・削除された場合や、破損している場合は実行を中止する。
承認内容を確認して新しい予定表を作る。保存予算なしの短縮試験の `verify-plan`、`verify`、`summarize` は
保存済みの承認内容を使うため、隣の承認記録を必要としない。保存予算を使う場合は再検査・再集計でも
共有ファイルを数え直すため、同じ絶対パスの実行ファイルを使い、承認済みのときは隣の承認記録と
証跡ディレクトリも元の場所に残す。
照合は誤混入検出用で、署名による認証は行わない。

## 遅延と診断の短縮試験

通常の起動状態で、標準5負荷と拡張4負荷をそれぞれ3方式、1・2ワーカー、100要求、上限1・8、2 seed を使う。
上で承認したバイナリでモードごとに標準120行と拡張96行を別の保存先へ出力し、入力列が一致することを確認する。

```sh
set -eu
for suite in smoke smoke-extended
do
  config="results/$suite-modes-$stamp.toml"
  sed 's/requests_per_worker = 1000/requests_per_worker = 100/; s/"throughput"/"latency", "diagnostic"/' "bench/$suite.toml" > "$config"
  for mode in latency diagnostic
  do
    bin=target/release/stm-bench
    if [ "$mode" = diagnostic ]; then bin=target/diagnostic/release/stm-bench; fi
    out="results/$suite-$mode-$stamp"
    "$bin" run --config "$config" --mode "$mode" --out "$out"
    "$bin" verify "$out"
    "$bin" summarize "$out"
    wc -l "$out/runs.jsonl"
  done
  diff -r "results/$suite-latency-$stamp/inputs" "results/$suite-diagnostic-$stamp/inputs"
done
```

## bit-flip 単独の短縮試験

上で承認したバイナリを使う。拡張負荷は `N=1024, R=17, W=8` と基準3方式に固定し、
`R=16` の標準負荷とは設定を分ける。処理率は各1,000要求、遅延・診断は各100要求とする。

```sh
set -eu
for mode in throughput latency diagnostic
do
  count=100
  bin=target/release/stm-bench
  if [ "$mode" = throughput ]; then count=1000; fi
  if [ "$mode" = diagnostic ]; then bin=target/diagnostic/release/stm-bench; fi
  out="results/bit-flip-$mode-$stamp"
  sed -e 's/^workloads = .*/workloads = ["bit-flip"]/' \
      -e 's/^read_cap = 16/read_cap = 17/' \
      -e "s/^requests_per_worker = .*/requests_per_worker = $count/" \
      -e "s/throughput/$mode/" bench/smoke.toml > "$out.toml"
  "$bin" run --config "$out.toml" --out "$out"
  "$bin" verify "$out"
  "$bin" summarize "$out"
  test "$(wc -l < "$out/runs.jsonl")" -eq 24
done
diff -r "results/bit-flip-latency-$stamp/inputs" "results/bit-flip-diagnostic-$stamp/inputs"
```

3方式 × 1・2ワーカー × 試行上限1・8 × seed 11・29 の各24行、除外0組を確認する。
`paired.csv` には `operation=all` と `operation=bit-flip` の各24行が入る。
`bits::bit_flip` の `[K, program_hash, READ_BOUND, WRITE_BOUND]` は
`[12, "e9451923ab8fded6", 1, 1]`。成功した試行では同じ語を1回ずつ読み書きし、反転前のビットを返す。

初期値は全セル0。SplitMix64 v1 の初期状態を `seed xor (worker << 32)` とし、
要求ごとに1回だけ引いた値を32で割った余りをビット番号とする。
例えば seed 11、ワーカー0の最初の要求は `{"BitFlip":[0,29]}` で、先頭の0は共有語のスロット番号。
試行上限に達した要求の値は `null`。ほかの失敗や `WouldBlock` は異常とする。
Global Lock は `Begin`、TL2 は `Read`、`WriteLock`、`Validation`、NOrec はこれら4種を許す。
NOrec では他の成功により語が元の値に戻ると、再検証後の2回目の CAS で `WriteLock` が起こり得る。

不一致時は[異常の調査](#再集計と異常の調査)に従い、入力とワーカー詳細の同じ要求位置を照合する。
成功だけでマスクの XOR を再計算し、スロット0の最終値と残り1,023セルの不変性を確認する。
各ビットの成功が m 回なら旧値1は ⌊m/2⌋ 回。1ワーカーでは各ビットの旧値が0から交互に現れる。
並行時の順序は[適合試験の履歴再生](../crates/stm-conformance/README.md#dsl-拡張の試験)で別途検査する。

## ring 単独の短縮試験

[証跡の収集と判定](#証跡の収集と判定)で承認した実行ファイルを使う。
各モードで3方式、1・2ワーカー、試行上限1・8、seed 11・29 の24行を検査する。

```sh
set -eu
stamp="$(date +%Y%m%d-%H%M%S)-$$"
for mode in throughput latency diagnostic
do
  count=100
  bin=target/release/stm-bench
  if [ "$mode" = throughput ]; then count=1000; fi
  if [ "$mode" = diagnostic ]; then bin=target/diagnostic/release/stm-bench; fi
  out="results/ring-$mode-$stamp"
  sed -e 's/^workloads = .*/workloads = ["ring"]/' \
      -e 's/^read_cap = 16/read_cap = 17/' \
      -e "s/^requests_per_worker = .*/requests_per_worker = $count/" \
      -e "s/throughput/$mode/" bench/smoke.toml > "$out.toml"
  "$bin" run --config "$out.toml" --out "$out"
  "$bin" verify "$out"
  "$bin" summarize "$out"
  test "$(wc -l < "$out/runs.jsonl")" -eq 24
  test "$(wc -l < "$out/paired.csv")" -eq 73
done
diff -r "results/ring-latency-$stamp/inputs" "results/ring-diagnostic-$stamp/inputs"
```

- 初期配列の0〜127番は ID 1〜128、128〜255番は0。256番は先頭0、257番は末尾128、残りは0。
  実効容量は255。要求数 q は各ワーカーで偶数とする。ワーカー・組の番号は0始まり。
  SplitMix64 v1 を `seed xor (worker << 32)` で初期化し、2要求ごとに1回引く。
  下位ビットが0なら挿入→取出し、1なら逆。挿入 ID は `129 + worker × (q / 2) + pair`。
  seed 11 のワーカー0の先頭2件は `{"Dequeue":[0,256,257]}`、`{"Enqueue":[0,256,257,129]}`。
  入力の先頭3引数は配列の基点と先頭・末尾を保管するスロット番号。
- `enqueue` と `dequeue` の `[K, program_hash, READ_BOUND, WRITE_BOUND]` は順に
  `[24,"025c1439f9234247",2,2]` と `[24,"bd85a0baa6de9e7d",3,1]`。
  `runs.jsonl` の `program_hash` は改行なしの ASCII 文字列
  `enqueue:025c1439f9234247;dequeue:bd85a0baa6de9e7d` の SHA-256。
- 挿入成功時は更新前の末尾位置、取出し成功時は先頭要素の ID を返す。
  並行時の `{"Failed":"WouldBlock"}` は値が `null`。両位置を読んで書込前に中止し、
  最終試行は競合に含めず、連続上限到達も途切れる。ワーカーの `errors`、行の `other_errors` には
  `WouldBlock` の件数を保存する。`paired.csv` の `would_block` と `would_block_rate` は
  `operation=enqueue` が満杯、`dequeue` が空、`all` が両者の合計を対象にする。
- 許容競合は Global Lock が `Begin`、TL2 が `Read`、`WriteLock`、`ClockReservation`、`Validation`。
  NOrec は `Begin`、`Read`、`Validation` に加えて挿入だけ `WriteLock` を許す。
  挿入が第1 CAS に失敗して再検証を通るには、他のワーカーによる挿入と取出しが各256件以上成功し、
  両位置が元に戻る必要がある。第2 CAS の失敗（`WriteLock`）にはさらに他者の成功が1件必要。
  取出しは一意な ID も読み、両位置が一周した後で同じ ID がその位置に戻ることはない。
- `expected_terminals` は設定上の候補を示す。例えば2ワーカーで各512要求なら NOrec の
  `WriteLock` は候補に入らず、各514要求なら挿入で候補に入る。全ワーカーの挿入要求が128件未満なら満杯、
  取出し要求が129件未満なら空も候補から除く。実績はさらにワーカー別に検査する。他者の挿入成功数を I、
  取出し成功数を D とすると、第2 CAS の回数 S とその失敗数 L₂ は
  `256 × S ≤ min(I, D)`、`512 × S + L₂ ≤ I + D` を満たす。
  診断版では S を CAS 総数からコミット成功数とコミット失敗数を引いて求め、L₂ に途中の競合も含める。
  通常版では最終競合が `WriteLock` の件数を両方の下限に使う。
- 診断の逐次成功1回の `(cas_attempts, validations, scanned_entries)` は、挿入が TL2 で
  `(3,1,6)`、NOrec で `(1,0,2)`、取出しが順に `(2,1,7)`、`(1,0,3)`。
  `WouldBlock` の最終試行では両方式とも2セルを読み、書込・コミット用 CAS は0回。
  読取ログの検索で1項目を走査する。NOrec の読取中の再検証は別に加算する。

不一致時は[再集計と異常の調査](#再集計と異常の調査)に従う。1ワーカーでは全要求が1試行で成功し、
FIFO の戻り順と取出し済みスロットも含む全セルを照合する。並行時は成功数から両位置と残件数を復元し、
各スロットへの挿入・取出し回数と、一意な ID の多重集合を照合する。未使用域や未書込のセルの不変性、
各ワーカー内の位置の進み方、空や満杯に届く可能性も検査する。同じワーカーで未挿入の ID を
先に取り出すことはできない。各取出しワーカーの観測した初期 ID が昇順で挿入 ID に先行し、
同一生産者の ID は取出し順とその後に続く残存順の双方で昇順となることも確認する。これらは必要条件であり、
並行 FIFO 順は[小規模な履歴の再生](../crates/stm-conformance/README.md#m6-2-の実行条件での照合)で確認する。

通常の入力で空・満杯が生じない場合も次の試験で両方を再現できる。試験専用に Global Lock の取得を競合させ、
2ワーカー分の固定入力で実 AOT の挿入・取出しを実行する。各操作800要求のうち満杯1件・空1件を
検査・集計し、各操作の成功数543・655、上限到達数256・144と照合する。

```sh
cargo +stable test --locked -p stm-bench ring_
cargo +stable test --locked -p stm-bench --features diagnostic ring_
```

## array-sum8 単独の短縮試験

[承認したバイナリ](#証跡の収集と判定)で各モードの予定表を検査し、そのまま実行する。
処理率は各ワーカー1,000要求、遅延・診断は100要求。各モードで3方式、1・2ワーカー、
試行上限1・8、seed 11・29 の24行、除外0組を確認する。
`paired.csv` はヘッダーと `operation=all`・`operation=sum8` の各24行からなる。

```sh
set -eu
stamp="$(date +%Y%m%d-%H%M%S)-$$"
for mode in throughput latency diagnostic
do
  count=100
  bin=target/release/stm-bench
  if [ "$mode" = throughput ]; then count=1000; fi
  if [ "$mode" = diagnostic ]; then bin=target/diagnostic/release/stm-bench; fi
  out="results/array-sum8-$mode-$stamp"
  sed -e 's/^workloads = .*/workloads = ["array-sum8"]/' \
      -e 's/^read_cap = 16/read_cap = 17/' \
      -e "s/^requests_per_worker = .*/requests_per_worker = $count/" \
      -e "s/throughput/$mode/" bench/smoke.toml > "$out.toml"
  "$bin" plan --config "$out.toml" --out "$out-plan"
  "$bin" verify-plan "$out-plan"
  "$bin" run --plan "$out-plan" --out "$out"
  "$bin" verify "$out"
  "$bin" summarize "$out"
  test "$(wc -l < "$out/runs.jsonl")" -eq 24
  test "$(wc -l < "$out/paired.csv")" -eq 49
done
diff -r "results/array-sum8-latency-$stamp/inputs" "results/array-sum8-diagnostic-$stamp/inputs"
```

- スロット0〜1,023の初期値はそれぞれの番号。ワーカー番号を0始まりとし、
  SplitMix64 v1 を `seed xor (worker << 32)` で初期化する。要求ごとに1回引いた値の下位7ビットで
  128組から一様に1組を選び、その8倍を先頭 b とする。seed 11 のワーカー0の先頭は
  `{"Sum8":232}`。この要求が成功すると232〜239の和1,884を返す。
- `loops::sum8` の `[K, program_hash, READ_BOUND, WRITE_BOUND]` は `[50,"075ff9a411ae652b",8,0]`。
  命令予算は256、ログ容量は読取17・書込8。成功時には8セルを読み、書込みはない。
  `runs.jsonl` の `read_commits` は `read8`、`sum8`、`contains8` の読取成功数を表し、この負荷では `commits` と一致する。
- 競合を許すのは複数ワーカーでの Global Lock の `Begin` のみ。開始失敗時は読取も書込みもなく、
  試行上限に達すると値は `null`。TL2 と NOrec は全要求が1試行で成功し、
  診断の CAS・再検証は0件、読取ログの検索で成功1件あたり0〜7項目を順に調べ、合計28項目を走査する。

不一致時は[異常の調査](#再集計と異常の調査)に従い、要求ごとに入力の b と成功値 `8b + 28`、
初期値と最終値を全セルで照合する。更新と並行する読取は[適合試験の履歴再生](../crates/stm-conformance/README.md#m6-2-の実行条件での照合)で確認する。

## list8 単独の短縮試験

[承認したバイナリ](#証跡の収集と判定)で単独の24行を各モードで検査する。
`paired.csv` は `all`、`contains8`、`swap-front` が各24行。拡張4負荷を一緒に検査する場合は
[処理率](#承認したバイナリでの短縮試験)と[遅延・診断](#遅延と診断の短縮試験)の `smoke-extended` を使う。

```sh
set -eu
stamp="$(date +%Y%m%d-%H%M%S)-$$"
for mode in throughput latency diagnostic
do
  count=100
  bin=target/release/stm-bench
  if [ "$mode" = throughput ]; then count=1000; fi
  if [ "$mode" = diagnostic ]; then bin=target/diagnostic/release/stm-bench; fi
  out="results/list8-$mode-$stamp"
  sed -e 's/^workloads = .*/workloads = ["list8"]/' \
      -e "s/^requests_per_worker = .*/requests_per_worker = $count/" \
      -e "s/throughput/$mode/" bench/smoke-extended.toml > "$out.toml"
  "$bin" plan --config "$out.toml" --out "$out-plan"
  "$bin" verify-plan "$out-plan"
  "$bin" run --plan "$out-plan" --out "$out"
  "$bin" verify "$out"
  "$bin" summarize "$out"
  test "$(wc -l < "$out/runs.jsonl")" -eq 24
  test "$(wc -l < "$out/paired.csv")" -eq 73
done
diff -r "results/list8-latency-$stamp/inputs" "results/list8-diagnostic-$stamp/inputs"
```

- セル0はルートで初期値1。共有配列 `[ListNode; 32]` の番号 i（1〜8）のノードの値はセル `2i−1` に i、
  リンクはセル `2i` に次の符号を置く。末尾リンク、残り24ノードと余剰セルは0。
- 各ワーカーの要求数は10の倍数。SplitMix64 v1 の初期状態は `seed xor (worker << 32)`。
  10件ごとに [0,1,…,9] を用意し、Fisher–Yates 法で i を9から1まで降順に動かして
  i 番目と `next() % (i+1)` 番目を交換する。0〜8は `{"Contains8":[0,key]}`、9は `{"SwapFront":0}`。
  先頭引数は保存画像でルートを置くスロット。実行中にたどった番号は含めない。seed 11 のワーカー0の先頭10件は
  1、交換、8、6、7、2、0、5、4、3 の順。
- `nodes::contains8` と `nodes::swap_front` の K/READ_BOUND/WRITE_BOUND はそれぞれ119/17/0と30/3/3。
  `program_hash` は `contains8:ca9312329961af84;swap_front:051f72126bc925e9` の SHA-256。
  探索成功はキー0なら0、ほかは1を返し、`read_commits` に数える。交換成功は1を返し、ルートと2リンクを更新する。
  交換成功数が奇数のときだけセル0、2、4が順に2、3、1になる。全1,024セルとの一致で長さ8、非循環、未使用域の不変性を調べる。
- 並列時に許す競合は Global Lock が `Begin`、TL2 が `Read` と交換時の `WriteLock`・`Validation`、
  NOrec が `Begin`・`Read`・`Validation` と交換時の `WriteLock`。他のワーカーの交換成功が NOrec の
  `Read` で最低2件、更新の2回目の CAS で最低2件、その失敗で最低3件必要になる。設定上の最大数で候補を絞り、
  記録された競合を実際の他者の交換成功数と照合する。診断では途中の競合も含む。
- 診断で探索の成功最終試行の読取数は先頭から j 番目の一致なら `2j`、不在なら17。キー1と2の順序は
  各ワーカー自身の交換を反映し、観測順序の変化が他者の交換成功数の範囲に収まることを確認する。
  交換成功があれば、少なくとも1人は自身の最初の成功交換までに逆順を観測していないことも確認する。
  `paired.csv`、`summary.csv`、`report.md` では `search_1_hit`〜`search_8_hit` と `search_8_miss` に
  `_commits`、`_read_slots`、`_write_slots` を付けた指標を使う。`all` と `contains8` で成功最終試行の件数とログ使用数の合計を示す。
  0件なら両使用数は `NA`、1件以上なら書込使用数は0。別操作・別負荷ではすべて `NA`。列は list8 を含む診断で追加する。
- TL2 と NOrec で r セルの探索成功時の検索走査は `r(r−1)/2`。交換成功は3読取・3書込で検索6走査。
  TL2 はさらに検証1回12走査、CAS 4回。ルート取得後は他者がリンクを新たにロックできず、
  解放途中のリンクに遭遇すると CAS の前に失敗する。`WriteLock` の試行の CAS は0〜2回。
  NOrec は再検証なしで CAS 1回、再検証の走査を検索走査に加算する。
  最終試行の `Read` 競合では、その時点の読取ログ全体を再検証した後に候補の再読で競合している。
  `Validation` 失敗は奇数なら走査0件、先頭のルート不一致なら1件。
  探索の再検証が失敗1回だけで通常の走査数が確定する場合、途中で不一致となるのはルートと
  先頭2リンク（ログの1・3・5番目）に限られる。版の変化で失敗すると読取済みの全項目を走査する。
  2件以上の走査や非空ログの再検証成功には、少なくとも2回の他者の交換が必要になる。
  先頭が p→q のとき、2回目の交換はルート、q のリンク、p のリンクの順に復元する。
  3番目の p のリンクが一致し、5番目の q のリンクで途中停止するには他者の交換が最低3回必要になる。
  読取ログがちょうど5件なら全件走査後の版変化もあり得るため、下限は2回のままとする。
  探索・交換の両操作について必要な他者の交換回数の下限を合算する。
  読取競合の前に k セルを読んだ試行では失敗した読取を含めて検索 `k(k+1)/2` 走査。
  途中の中止が複数あるときは、保存した件数と読取総数から求めた範囲を使う。

不一致時は[異常の調査](#再集計と異常の調査)に従い、操作順、探索キー、交換成功数、ルートと全リンクを再計算する。
9件以上、循環、不正参照、読取容量16での17セル読取は[適合試験で再生](../crates/stm-conformance/README.md#m6-2-の実行条件での照合)する。
通常の8件での `Aborted(3)`、空リストの `WouldBlock` や容量失敗は異常として組全体を除外する。

## 計時区間と計数の定義

- `ring` と `list8` は [共通の取引定義](../crates/stm-workloads/src/shared.rs)から通常版と
  `measured` 版を生成する。計測用の共有宣言にはそれぞれ766語、959語の余白があり、どちらも1,024セルを保つ。
  [入出力の変換](../crates/stm-bench/src/measure/padded.rs)では、未使用ノードを含む全リンクを検査し、
  0を空、1〜32をノード番号として扱う。取引は空を確認してから0始まりの添字に変換する。
  初期値の変換と終了後の全語の回収は計測区間に含めない。
  [移行前後の照合](../docs/validation/shared.md)では全9取引のプログラムと生成器が変わっている。異なるビルドの測定行は混用しない。
- 全モードで別ストアによるウォームアップ後に初期配列から再生成する。スレッド生成、固定、作業領域と要求数分の結果領域の確保を終えた全員が揃ってから開始ゲートを解放する。各ワーカーは入力の添字と基点を検査し、要求順に論理添字と引数を用意してから準備完了を通知する。全ワーカーの終了後にこの配列を解放する。
  準備に失敗した場合は開始を取り消し、生成済みスレッドをすべて回収する。失敗したワーカーの番号と原因は `failure.txt` で確認できる。
  `elapsed_ns` はゲート解放の直前から最後のワーカーが結果を書き終えた直後までの単調時計 `Instant` の差。処理率とその比に使うのは `throughput` の値だけ。
- `latency` では準備した引数を使い、`bind` の直前から再試行を含む `run` の戻りまでを各要求で計時する。ワーカー詳細の `latency.ns` は順番どおりのナノ秒値、`latency.frequency` はナノ秒値ごとの標本数。ゼロも保存する。
  `latency.clock` は配置後・開始前のワーカー別校正結果。`min_positive_delta_ns` は連続4,096区間の正の差の最小値（観測上の分解能）。
  `read_batch_ns / samples` は別に4,096回読み、結果を `black_box` に渡したループの1回あたりの費用（ns）。遅延標本からの差引きは行わない。
- `diagnostic` ではワーカー別の `diagnostic.requests` に要求ごとの観測、`diagnostic.totals` に `counts` の和を保存する。
  `begin_failures`、`aborts`、`commit_failures`、`commits` は開始失敗、本体中止、コミット失敗、コミット成功の試行数。
  `read_calls` と `write_calls` は失敗も含む SPI 呼出回数。`read_slots` と `write_slots` は成功した共有読取・書込を各試行内でスロット別に重複排除した件数の和。保留書込の読取は新しい共有読取に含めない。
  `final_read_slots` と `final_write_slots` は最後の試行だけの使用数。
- `diagnostic.requests[].counts.conflicts` は最終競合を含む理由別の試行数。添字0〜4は順に `Begin`、`Read`、`WriteLock`、`ClockReservation`、`Validation`。
  `final_conflict` は最終試行での競合の添字。競合以外の終了なら `null`。
- `lock_hold_ns` は Global Lock の取得に成功した `begin` の戻り直後から `commit` または `abort` の戻り直後までの合計 ns。SPI から観測可能な区間で、解放後の後始末と観測処理を含み、取得直後の内部処理は含まない。開始失敗の寄与は0。TL2・NOrec の内部保持時間は `null`。
- `diagnostic.native_by_operation` はワーカー内で操作ごとに専用 `Context` を使い、全員の終了後に `take_counters` で取り出す。再度回収してリセットを検査する。
  TL2・NOrec の `cas_attempts` は失敗を含む CAS 回数、`validations` は途中で競合した検証も含む検証パス数、`scanned_entries` は検索・検証で調べたログ項目数（TL2 は所有権検索を含みソートや公開・解放を除く）。
  再検査では最後の試行を除いた競合理由・読書き件数が、途中の中止・コミット失敗回数に対応することも確認する。
  TL2 は所有権検査を含めた走査の下限、NOrec は読取競合、検証失敗、第2 CAS に必要な再検証数を調べる。
  逐次実行では8セル読取の走査は28件、加算と bit-flip は TL2 で2件・NOrec で0件、振替は TL2 で8件・NOrec で2件。
  Global Lock が提供しないこの3項目は `null`、提供する方式での実測ゼロは `0` とする。

## 保存形式と再生

形式8では、計測ホストで入力とワーカー詳細をそれぞれ Zstandard レベル3の単一フレームに保存する。
ビルドには C コンパイラも必要。実行時には `zstd` コマンドは不要。
入力はウォームアップ前に保存・再生する。ワーカー詳細は計時終了後に圧縮を完了し、
対応する測定行を書き終えてから次のウォームアップに進む。非圧縮の JSON ファイルは作らない。

| ファイル | 圧縮前の SHA-256 | 圧縮の記録 |
|---|---|---|
| `inputs/<workload>-<workers>-<seed>.json.zst` | `manifest.json` の `schedule.inputs[相対パス].sha256` と各行の `input_hash` | `schedule.inputs[相対パス].compression` |
| `workers/<run_id>.json.zst` | `runs.jsonl` の `details_sha256` | 同じ行の `details_compression` |

圧縮の記録は共通で、`codec = "zstd"`、`level = 3`、圧縮前のバイト数 `bytes`、圧縮後のバイト数
`compressed_bytes` と `compressed_sha256` を持つ。検査・集計は1ファイルずつ、
前後のバイト数と両ハッシュ、JSON とフレームの末尾まで照合する。切断、末尾の空白、連結フレームも拒否する。
入出力には 128 KiB のバッファを使い、展開窓の上限は 2 MiB とする。
入力の展開上限は設定から再生成した正確な長さ。詳細は検証済みの予定ワーカー数を P、全ワーカーの予定要求数を Q とし、
ヘッダー・最終セル用 256 KiB、ワーカーごとの配置・計数用 8 KiB × P、要求配列用 B × Q バイトの和を上限とする。
B は処理率128、遅延256、診断1,024バイト。圧縮後は圧縮前の2倍＋128 KiB を上限とする。
いずれも破損検出用で、ディスクの使用見込みとは別に扱う。

同じ記録を保存前と展開後で比較する回帰試験は以下で実行できる。標準と拡張の両方で
処理率1,000要求、遅延・診断100要求を使い、全要求、最終セル、検査結果、集計3表を照合する。

```sh
cargo +stable test --locked -p stm-bench --bin stm-bench details::tests
cargo +stable test --locked -p stm-bench --bin stm-bench --features diagnostic details::tests
```

- 元設定を `config.toml` に保存し、解決した設定、生成条件、CPU と
  `[K, program_hash, READ_BOUND, WRITE_BOUND]` を `manifest.json` に保存する。`mixed` には
  `read8:<16桁の小文字16進数>;transfer:<同形式>` の SHA-256 を使う。
- `manifest.json` の `expected_terminals` は、設定した方式・負荷・ワーカー数・操作ごとの許容終了理由を列挙する。
  各行の `backend`、`workload`、`workers`、`operation` で対象を特定し、`allowed` をワーカー詳細の `terminal` と照合する。
  例えば TL2 の `mixed` で並列の `read8` が取り得る値は `["Committed",{"RetryLimit":"Read"}]`。
  更新専用の `WriteLock`、`ClockReservation`、`Validation` は同じ負荷の `transfer` に限る。
  1ワーカーでは競合は許容しない。上限・seed で変化しない規則は共通とする。
  `verify-plan`、`run --plan`、`resume`、`verify`、`summarize` は設定から許容一覧を再生成し、不一致なら処理を中止する。
- `inputs/` の圧縮前の内容は初期配列、ワーカー番号順の要求列を含む空白なしの UTF-8 JSON。
  要求は `Read8` の添字列、`Increment` の添字、`Transfer` の送金元・先・額、`BitFlip` の添字・ビット番号を持つ。
  圧縮前の JSON 全体の SHA-256 を入力ハッシュとする。手法と試行上限をまたいで
  同じ列を再生し、検証時に生成し直したバイト列と照合する。
  `mixed` は各10件中1件を組内送金にするため10の倍数を指定する。
  `Sum8` は連続8セルの[先頭番号](#array-sum8-単独の短縮試験)を持つ。
  `ring` と `list8` の操作と保存引数、複合ハッシュの順序は[ring](#ring-単独の短縮試験)・[list8](#list8-単独の短縮試験)の各手順を参照。
- ワーカーは明示指定または自動選択した各物理コアに1本ずつ固定する。
  物理コア不足時は開始しない。private-inc は32セル間隔で、
  計測対象のストアの実アドレスと各方式のセル配置から専用ラインを検査する。
  周波数は開始前の標本で、未取得時は `null` とする。
- 短縮試験では各 seed の設定順に方式を循環移動する。`run_order` は組内の0始まりの順序。
  別ストアで全入力をウォームアップ後、新しいストアとスレッドで計測する。
  開始ゲート解放から最後の処理終了までを計り、結果と成功ビットは各ワーカーの
  確保済み領域に記録する。処理率の計測では要求別の時計読取、履歴、診断カウンタを加えない。
- `runs.jsonl` は1反復1行。`workers/<run_id>.json.zst` にはワーカー別の戻り値、
  試行数、競合数、成功ビット列（下位ビットから順）、終了理由別件数と
  連続上限到達長、最終セル、配置、経過時間を保存する。
  `operations`、`terminal`、`attempts`、`conflicts`、`nonfinal_conflicts` は同じ配列添字が同じ要求を指す。
  `conflicts` は最後も含む競合数、`nonfinal_conflicts` は再試行に進んだ数。
  `terminal` は `Committed`、最後の競合理由を伴う `RetryLimit`、理由を伴う `Failed`。最後の競合理由ごとの件数を `last_conflicts` にも保存する。
  `backend` は設定 ID、`measured_id` は実行した具体型の ID（TL2・NOrec の診断版には `-diagnostic` が付く）。
- 計測終了後に、実行した型から取得した方式 ID、`run_id`、入力ハッシュ、
  ビルド ID、環境 ID を詳細にも記録する。`run_id` は負荷・ワーカー数・seed・試行上限・方式を識別する。
  同じ値を返す方式同士や、同じ方式で seed や試行上限が違う詳細ファイルの取り違えも検査できる。
- `verify` は入力・方式・条件ごとに必要な全行を照合する。欠落・重複した ID は該当組の失敗として別に数え、
  残りの ID について JSONL の物理的な行順を `schedule.rows` と比較する。順序が異なる位置の組を除外する。
  詳細の識別情報を期待値と比較し、
  展開した JSON 全体のバイト列から求めた SHA-256 を各行の `details_sha256` と照合する。
  `started.txt` はウォームアップ直前に実行 ID を1行追記する。中断時は末尾 ID を予定表・測定行と突き合わせる。
  通常の実行エラーでは `failure.txt`、ウォームアップの照合失敗では `<run_id>-warmup-error.json.zst` と圧縮記録 `<run_id>-warmup-error.json` も確認する。
  短縮設定に独自のタイムアウトはない。外部中断で書き込めなかった行は欠落、
  `status` が `timeout` の行は異常終了として扱う。
  `started.txt` の開始 ID に対しても欠落・重複・残りの順序を検査する。
- 各ワーカー、全体と操作別の要求数 Q、試行数 A、成功数 C、競合数 F、上限到達数 L、非競合失敗数 E を再計算する。
  条件未成立 B、想定外終了 X とし、`E = B + X`、`Q = C + L + E`、`A = C + F + E`、
  `Q ≤ A ≤ Q × max_attempts` を確認する。標準5負荷では B と X はともに0。失敗は `other_errors` に理由別に保存する。
  上限到達の最後の競合も F に含める。各操作の合計を全体と照合し、方式ごとの成否や試行数の違いは許す。
- `verify` は異常があれば非ゼロで終了する。`summarize` は同じ検査を行い、異常があった負荷・ワーカー数・試行上限・seed の
  組を全方式分まとめて除外する。除外があっても集計できれば終了コードは0。除外された各組と理由は `report.md` の Exclusions に残る。
  破損したデータによる報告の肥大化を防ぐため、方式ごとの検査エラーは UTF-8 で最大1,024バイトとし、省略箇所を `...` で示す。
  対象の負荷・ワーカー数・試行上限・seed は別に記載する。
  `started.txt` と `runs.jsonl` の一方だけが欠けた場合は、その実績を0件として検査する。
  `verify` は失敗し、`summarize` は全組を除外して条件と理由を残す。
  両方ともない予定表、実績ファイルの読み取りエラー、設定・予定表の破損、予定外の ID、組を特定できない行では両コマンドとも失敗する。
  型が不正でも実行 ID が読める行は該当組を除外する。最終行の書込み中に中断された場合も、
  それ以前の ID が予定どおりで、開始 ID が次の予定行までちょうど1件多く、JSONL の末尾がその行の
  書込み途中と判断できれば、その組を除外して前の組を残す。共通予算の対象では JSON や開始 ID が
  完結していても末尾の改行がなければ未完とする。各ログは通常ファイルに限り、各512 MiB、20万行、
  1行あたり開始 ID は256バイト、JSONL は1 MiB を超えると検査を中止する。

### 中断した予定表の再開

[本測定の事前検査](#本測定の事前検査)の例で `run --plan` が中断した場合、同じ `root` と
承認済みの `bin` を使う。障害の原因を確認し、停止した結果ディレクトリを `prior` に指定する。
未承認の短縮試験、共通予算のない予定表、`run --config` は再開対象外。

```sh
set -eu
prior="$root/raw"
next="$root/recovered-$(date +%Y%m%d-%H%M%S)-$$"
"$bin" resume "$prior" --out "$next"
"$bin" verify "$next"
"$bin" summarize "$next"
"$bin" summarize "$next" --out "$next-tables"
for file in paired.csv summary.csv report.md
do
  cmp "$next/$file" "$next-tables/$file"
done
"$bin" budget "$root"
```

- 再中断したら、そのときの `next` を次回の `prior` にし、新しい別の保存先を使う。
  `manifest.json` の公開より前に止まった場合、測定はまだ始まっていない。前の `prior` からやり直す。
  初回の実行なら `run --plan` を別の保存先でやり直す。中断したディレクトリも容量に含める。
- 短縮設定でも毎回、共通ルートを排他し、`budget.plan` の元予定表に対して G05、実行ファイル、
  設定、モード、入力の再生成、環境と CPU 配置を検査する。周波数はその都度採取する。
  全世代の記録から開始 ID、測定行、入力と詳細を照合して、取り直す範囲を決める。
- **再測定の単位**は同じ負荷・ワーカー数・seed の全方式と全試行上限。基準3方式は上限1・8の計6行、
  7方式の短縮設定は14行になる。欠落、不完全な末尾、入力や詳細の破損、検査失敗のある単位を、
  最初の未完単位から元の予定順に全行取り直す。途中まで成功した行は採用しない。
  欠落より後の完了単位も保持する。検査・集計の除外は従来どおり試行上限別の全方式1組で行う。
- ID の重複や順序の矛盾、書き手 ID 幅の欠落や不一致、異なるビルド・環境・予定入力の識別情報、追跡できない履歴では
  再開を拒否する。予定外の ID や組を特定できない破損では `verify` と `summarize` も両方失敗する。
  元記録を修正して再利用せず、異常の原因を取り除いて別の保存先で実行する。
- `budget ROOT` は未完の予定表に対して全行の実行を見込む。`resume` の事前検査では対象予定分を
  未完単位の入力・詳細・行ごとの固定費・復旧余裕と、新規の設定・履歴込みの manifest・完了印に置き換える。
  既存の中断分や一時ファイル、他の未完予定、失敗用予約も含め、残予算・空きが不足すれば開始しない。
  全単位が有効なら新しい測定は行わず、履歴と空のログを持つ結果を作る。
- 再開先の `started.txt`、`runs.jsonl`、`inputs/`、`workers/` は今回測定する分だけを持つ。
  `manifest.json` の `schedule.rows` は元の全予定 ID。`resume.parent` は直前の保存先の絶対パス、
  `parent_sha256` はその manifest の SHA-256。`resume.inherited` の各要素は予定 ID と同じ並びで、
  `null` は今回測定する行、文字列は親から採用した行の照合値。開始記録と JSONL の各1行を改行込みで
  SHA-256 にし、2つの小文字16進文字列を順に空白なしの JSON 配列にして再度 SHA-256 にかける。
  親をたどり、その行が `null` か `resume` 欄がない世代で実測値と周波数標本を確認できる。
  予定表と全世代を元のパスに保管する。採用元が壊れた場合も他世代の標本で補わない。
- 再開完了時に全予定 ID の採用が各1件であることを再検査してから `complete` を保存する。
  `verify` と `summarize` にも最新の結果を指定し、検査行数、除外0組、同じ結果から再集計した3表の一致を確認する。
  `wc -l` で再開先のログだけを数えても採用総数にはならない。

通常版・診断版の再開試験は、隔離した release バイナリのコピーと模擬証跡を使う。

```sh
cargo +stable test --locked --release -p stm-bench --target-dir target/resume-tests --test storage recovery::
cargo +stable test --locked --release -p stm-bench --target-dir target/resume-tests --test storage --features diagnostic recovery::
```

### 集計表の読み方

- `paired.csv` は有効な測定行ごとに `operation=all` と各操作を出す。単一操作でも両方を出す。
  `mixed` は `read8` と `transfer` に分け、加算は `increment` とする。
  拡張4負荷の短縮試験で除外がなければヘッダーを除いて240行。`ring` で `enqueue` と `dequeue`、
  `list8` で `contains8` と `swap-front` を分ける。
  `run_id` と `input_hash` で元データをたどる。標準の短縮試験で除外がなければヘッダーを除いて3方式264行、7方式616行。
- `commits_per_second` は処理率測定の経過秒で当該操作の成功数を割る。`ratio_to_global` は同じ組・同じ操作の Global Lock に対する処理率比。
  両指標は `throughput` だけで計算する。分母ゼロ、基準方式なし、対象外のモードは `NA`。
  `success_rate` は C/Q、`conflict_rate` は F/A、`retry_limit_rate` は L/Q、`would_block_rate` は B/Q、
  `failure_rate` は (L+E)/Q、`attempts_per_request` は A/Q。各分子・分母の件数も併記する。
- `worker_N_success_rate` と `worker_N_max_retry_streak` は0始まりのワーカーごとの成功率と連続上限到達の最大長。
  各操作ではその操作だけを抜き出した要求順で数える。全ワーカー中の最小成功率と最大長も示す。
  共通ヘッダーにある未参加ワーカーの値は `NA` とし、集計表では参加ワーカーだけを扱う。
- `latency` の `committed_*`、`retry_limit_*`、`would_block_*` は反復内の操作・終了理由別に
  全ワーカーを合わせた標本数、p50・p95・p99・最大値（ns）。標本数0の分位点と最大値は `NA`。
  `success_rate_delta` と各 `*_p99_delta_ns` は、同一方式・負荷・並列度・操作・seed・入力で両組が有効な場合に
  上限8から上限1を引いた差を上限8側に載せる。上限1側、片側欠測は `NA`。
- `last_conflicts_*` は上限到達時の最終競合だけを理由別に数える。`nonfinal_conflicts` は途中の競合数。
  `diagnostic` の `conflicts_*` は途中と最後を合わせた理由別件数。ほかの診断項目も
  [計数の定義](#計時区間と計数の定義)に従ってワーカーと要求を合算し、未提供は `NA`、実測ゼロは0とする。
- `summary.csv` は条件・方式・操作・指標別の表。`planned`、`included`、`excluded` は予定・有効・除外した組の数。
  `samples` は値のある反復数、`missing` は有効な組のうち値のない反復数を表す。
  比や差も各 seed で計算した後に等重みで集計する。反復をまたいで遅延標本を混ぜない。
  反復内と反復間で共通して、昇順の n 件の0始まり位置 `(n-1)q` を線形補間する。
  遅延標本は `u64` のナノ秒値として保持する。反復内の百分位点は 1/100 ns、遅延についての反復間の
  四分位点と四分位範囲は 1/400 ns 単位の整数で計算する。負の差も含め、小数点以下9桁の十進出力まで
  補間結果を保持する。この桁数は時計の分解能を示すものではない。
  中央値と第1・第3四分位数、両四分位数の差を出す。全 seed を除外した条件も残し、
  標本数と欠測数は0、中央値・四分位数・四分位範囲は `NA` とする。`report.md` にも同じ統計と計測条件を載せる。

### 再集計と異常の調査

許容終了理由を保存する manifest と測定行は標準・拡張とも `schema_version = 8`。
保存予算を使った場合は[共通ルートの手順](#6設定の保存上限と見積もり)に従い、予定表作成時と同じ絶対パスの
実行ファイルを使って、再集計先もルートの下に置く。
以下は保存予算なしの短縮試験の例。旧形式（版1〜7）の再検査・再集計にも測定時の
`$audit/stm-bench` を使える。診断は `$diag/stm-bench` を使う。
版番号を書き換えず、保存したバイナリで `verify DIR` を実行する。集計列と対応オプションは当時の版に従う。
`summarize DIR` は DIR の集計3ファイルを更新する。新しい保存先を指定すると元の表も保持できる。

```sh
set -eu
out="results/smoke-$stamp"
tables="$out-tables-$$"
"$audit/stm-bench" verify "$out"
"$audit/stm-bench" summarize "$out" --out "$tables"
for file in paired.csv summary.csv report.md
do
  cmp "$out/$file" "$tables/$file"
done
```

異常時には元の出力先を保存し、`verify` のエラーと `summarize DIR --out NEW` の除外理由を確認する。
`manifest.json` の `schedule.rows`、`started.txt`、`runs.jsonl` を照合し、該当 ID の `workers/<run_id>.json.zst` と
`inputs/<workload>-<workers>-<seed>.json.zst` の SHA-256 や操作順、終了理由を調べる。
形式8の `smoke` で検査済みのファイルを個別に照合する例を示す。Bash と `zstd` コマンドを使う。
各ファイルで最初の出力が圧縮後、次の出力が圧縮前の SHA-256 になる。

```bash
set -euo pipefail
for path in "$out/inputs/read8-1-11.json.zst" "$out/workers/v64-read8-1-11-1-global-try.json.zst"
do
  sha256sum "$path"
  zstd -dc "$path" | sha256sum
done
```

集計書込みの中断で `*.tmp` が残った場合も新しい集計先を使う。再測定時は原因を修正し、新しい出力先で組全体を取り直す。
同じ入力を再生しても並行時の競合順序は変わり得る。ビルド変更前後の行を混ぜない。
既知データの照合は `cargo +stable test --locked -p stm-bench --test aggregation` と同じコマンドに `--features diagnostic` を付けたもので実行する。
