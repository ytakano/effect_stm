# D5a・WM3a の予定表、実行、検査と再集計

[D5b・WM3b を独立した各一晩に収める新計画](../../plan/linux_evaluation.md)では通常操作を各人16,000件にする予定。
以下の現行 `full` は各人10万件で、新計画の予備測定と時間制御は未実装。

[実装計画 §7.11〜7.12](../../plan/rust_stm_implementation_plan.md#711-メモリ順序の最適化の評価)の
比較実験で使う。[ビルドと版別の G05](variants.md)を先に実行する。
`segment` は FreeList の型付きリスト、`ordering` はプールを使わない固定9負荷を扱う。
どちらも通常版の基準バイナリからリポジトリのルートで起動する。
[短縮試験の検査記録](../../docs/d5a_wm3a_validation.md)も参照。

## 短縮試験

Linux x86_64、Python 3.11 以降を使う。既定では制御に CPU 0、ワーカーに 2 と 4 を使う。
3個の異なる物理コアに対応し、プロセスが使用できることを確認する。
`root` はビルド手順の `--out` で、通常版と診断版を含む。各出力先は新規ディレクトリにする。

```sh
set -eu
python3 -B -m unittest bench.evaluation.test_comparison bench.evaluation.test_comparison_stats
out=$(mktemp -d results/d5a.XXXXXXXX)
bin="$root/normal/baseline/stm-bench"
for suite in segment ordering
do
  "$bin" "$suite" plan --builds "$root" --storage-bytes 8589934592 --out "$out/$suite-plan"
  "$bin" "$suite" verify-plan "$out/$suite-plan"
  if test "$suite" = segment
  then
    "$bin" segment audit "$out/segment-plan"
  fi
  "$bin" "$suite" run --plan "$out/$suite-plan" --out "$out/$suite-run"
  "$bin" "$suite" verify "$out/$suite-run"
  "$bin" "$suite" summarize "$out/$suite-run" --out "$out/$suite-tables"
done
```

短縮設定では seed 1・2、各1・2ワーカー、各20要求で別ストアの予熱と本番を行う。
拡張と取消しは1人で各4要求。各行の実行ファイルには比較対象の方式と同期条件を指定する。
`--ids tl2,norec`、`--widths 32`、`--modes throughput,latency`、`--workloads churn` のように
予定を絞れる。CPU 番号を変更する場合は `--control-cpu` と `--worker-cpus` を指定する。
`--baseline-only '除外の理由'` は `segment` で全候補を事前に外し、通常の A・B と管理の B を残す。

次のスクリプトはこの手順を自動化し、再集計した全ファイルのバイト一致も検査する。
`--recovery` は別の小さい予定に記録の欠落、入替え、中断を注入する。
スクリプトの `--ids` は空白区切りで、先頭方式を復旧検査に使う。
`--audit` には glibc と C コンパイラが必要。監視用の実行結果は本番表から分離する。

```sh
python3 -B bench/evaluation/check_comparison.py segment --builds "$root" \
  --out "$out/segment-check" --audit --recovery
python3 -B bench/evaluation/check_comparison.py ordering --builds "$root" \
  --out "$out/ordering-check" --recovery
```

## 参加条件と順序

| 比較群 | 基準 SeqCst | 変更候補 Release | 同期 |
|---|---|---|---|
| 固定9負荷 | A | C | handoff |
| リストの通常操作 | A 固定長、B 区画版 | なし | parallel |
| リストの通常操作で候補がある条件 | A、B | C 固定長、D 区画版 | handoff |
| 拡張・取消し | B | D | 1ワーカー |

- [WM2 の判定](../../verification/weak-memory/README.md#判定と-wm3-への引継ぎ)に従い変更は1箇所ずつ。
  Global Lock は幅共通で、両幅を選ぶ場合は64に集約する。TL2、NOrec、2PLSF、Multiverse は32・64。
  DCTL・DCOTL は書き手 ID の変更により32だけ。`2plsf-segmented` は固定長側に適用箇所がない。
- 固定9負荷の標準5負荷は7方式、拡張4負荷と診断は Global Lock・TL2・NOrec。
  Global Lock 以外は変更箇所に到達しない `read8` と `array-sum8` の対を作らない。
  更新を含む負荷でもすべての要求が変更箇所に達するとは限らない。
- リストは上の3方式で `sum`、`replace_pair`、`churn`（push と pop）を使う。
  TL2・NOrec の `sum` は A・B のみ。容量2、固定長11語、区画版は固定部14語と4語の2区画。
  試行予算512、R=14、W=10。通常操作では拡張せず、満杯と空を操作別に集計する。
  全ノード、根、空き情報、世代、最終値と応答を照合する。並行時は保存則と不変条件を調べる。
  逐次の場合は push と pop の順序も再現する。
- `grow` と `cancel` は初期1区画を満杯にする。初回失敗、予約、取引外の確保・初期化、
  公開と再投入、または取消し、最終応答までの全体を記録する。外側の再投入は最大1回。
  正常な明示取消しを `cancelled` として完了件数に含める。成功した追加後の pop、縮小、
  TL2・NOrec の退役後の解放は全体時間の外に記録する。
  [区画版の論証](../../verification/weak-memory/segments.md)が扱う経路に限定する。
- 方式・幅・負荷・モード・人数・同期・seed が同じ全構成と試行上限1・8が1組。
  seed ごとに先頭を1つ進め、12反復では各位置に同数回置く。前半6回は1→8、後半は8→1。

### 引渡しの前提

`parallel` では複数人の要求を同時に受け付ける。候補版はこの条件を拒否する。
`handoff` は1人なら同一スレッド順、複数人なら
[Turn](../../crates/stm-bench/src/ordering.rs) を使い、応答後に次の人へ権利を渡す。
処理率には引渡し待ちを含める。要求別の遅延は権利取得後から計る。

初期化後の最初の所有者はワーカー0だけである。所有者は開始から全再試行、最終応答まで
所有者番号を変更しない。完了後の Release CAS が次の番号を一つだけ公開し、次の所有者は
Acquire でその番号を観測してから開始する。各自の前回の引渡しより古い自分の番号を、
同じ atomic の一貫性により再度使えない。従って各引渡し後も所有者は1人で、直前の要求と
その中止処理は次の開始に先行する。異常終了時の取消し番号は通常の CAS で上書きできない。
この帰納関係は人数、反復数、試行上限に依存しない。拡張は同一スレッドで行い、回収前に
旧表の利用者を中止するまで退役分を保持する。固定長と区画版にそれぞれの WM2 の前提を適用する。
この試験から、同期なしの競合時の安全性や候補版の並列性能を推定しない。

## 保存と復旧

`plan.json` と `plan.sha256` は実行先にも保存する。実行順、事前除外、ビルド、環境、
判定基準を記録し、検査時に参加表とビルド証跡を再照合する。バイナリは絶対パスで参照する。

形式2では、正常な組は再集計に必要な情報を残す。要求ごとの原記録は異常時だけ保持する。

1. `run` は比較組の各行について、本測定の結果を構築した時点で入力列、応答、計時値、最終状態などを
   `raw-NNNNNN-I.json.zst` に一時保存してから最終検査を行う。比較する行の入力ハッシュと、
   同一ストア内の配置・プログラムを照合する。
2. 指定バイナリで各原記録を復号・再検査し、再生成した行が測定時の行と一致することを確認する。
   成功応答と管理操作の各段階の時間配列は、件数・合計 ns・p99 の100倍の整数にまとめる。
   標本がなければ p99 は `null`。操作別・終了理由別の統計値、診断、入力と原記録のハッシュも残す。
3. 変換前後で対ごとの比や差を含む全指標を照合する。`group-NNNNNN.json` に
   集計用の行と、予定表のハッシュ・組番号・保存行から計算した SHA-256 を書き込む。
   ファイルとディレクトリの同期後に、その組の一時ファイルを削除する。

検査に失敗した場合は停止し、その時点までに出力した原記録を残す。
原記録の作成前に失敗した要求や、正常な組の保存完了後に発生した破損では原記録を復元できない。
`verify`、`summarize`、`resume` は保存行のチェックサム、構成、件数と指標を検査する。
一時ファイルが残った組は未完了とする。正常な組からは既定の表を再生成できるが、
個々の応答の再検証や新たな分位点の計算はできない。
既存の形式1は従来の容量計算と原記録の再生を維持する。どちらの形式も
[ビルドの照合](variants.md#保存内容と再検査)に測定時と同じ Rust ソース、設定、実行ファイルと証跡が必要になる。
過去の記録を検査するときは、測定時のリビジョンのソースツリーと記録済みのバイナリのパスを使う。

不正な組があれば `verify` は失敗し、`summarize` は組全体を欠測にする。
`resume` は検査済みの組をコピーし、欠落・中断・不一致の組を全構成・両試行上限で取り直す。
未知のファイル、予定表やビルド証跡の不一致では処理を止める。出力は元のディレクトリの外に置く。

```sh
"$bin" segment resume "$out/segment-run" --out "$out/recovered"
"$bin" segment verify "$out/recovered"
"$bin" segment summarize "$out/recovered" --out "$out/recovered-tables"
```

## 集計と本測定への引継ぎ

`paired.csv` に同じ seed 内での値と比較、`summary.csv` に各反復を等重みとした中央値、
四分位点、有効数、欠測数を保存する。`exclusions.json` は事前除外と検査で無効になった組を分ける。
`report.md` で条件ごとの有効数を確認する。比は B/A、C/A、D/B と4構成の処理率の
`(D/B)/(C/A)`。成功率差はポイント、成功応答の p99 差は ns。成功率と p99 は試行上限間の差も出す。
操作別の時間は終了理由ごとに分ける。分母ゼロと未提供値は NA。診断値は処理率判定に使わない。

本測定では [事前指定した対象](comparison_stats.py) の hot-inc、private-inc、transfer、
bit-flip、ring、replace_pair、churn で処理率比105%以上、その他で97%以上、成功率差−1ポイント以上、
成功 p99 比105%以下、共有・作業領域の比110%以下を C/A・D/B に要求する。
12個の対の値の昇順第3〜10標本を判定区間とし、全域が基準内なら pass、全域が外なら fail、
境界をまたぐ場合と欠測時は hold とする。短縮試験は記述統計だけを出す。
本測定でも全条件の検討と安全性の確認が済むまで採用を決定しない。

本測定は [HX90 の専用起動](../hx90.md)と本測定用 G05 合格後に、別のビルドと出力先を使う。
`plan` に `--profile full --worker-cpus 2,4,6,8,10,12,14` を加える。
通常1・2・4・7人、診断1・7人、各10万要求、管理操作は1人で128要求、seed 1〜12。

## 保存容量の見積もり

`estimate` はビルド前に実行できる。予定の選択条件は `plan` と共通で、測定やファイルの作成は行わない。

```sh
for suite in segment ordering
do
  python3 -B bench/evaluation/comparison.py "$suite" estimate --profile full --worker-cpus 2,4,6,8,10,12,14
done
```

| 全条件 | 行数 | 要求数 | 形式1の見積もり | 形式2の既定の見積もり |
|---|---:|---:|---:|---:|
| segment | 18,240 | 6,393,661,440 | 6.87 TB | 3,417,350,144 B |
| ordering | 26,976 | 9,619,200,000 | 12.15 TB | 4,225,892,352 B |

形式2の合計は約7.64 GB。復号時の展開上限と一時ファイルの圧縮後の枠を分ける。
通常操作の1行の枠は 64 KiB ＋ 128 B × ワーカー数 × 各ワーカーの要求数。
`--compressed-bytes-per-request` で128の部分を1〜1,152の整数に変更できる。
圧縮後の枠は展開上限＋4 KiB までとし、
少数の管理操作 `grow`・`cancel` には常にこの上限を使う。

全組の保存行に1行あたり32 KiB、同時に存在する最大1組分の圧縮後の原記録、
各ファイルの管理用に8 KiB を見込む。圧縮後の枠を超えた場合に備え、
さらに1行分の最大展開上限＋4 KiB を見込む。
以上を復旧用と合わせて2部とし、実験ごとに16 MiB を加える。
`plan` は `--storage-bytes` と空き容量を、`run` は空き容量を検査する。
`resume` は出力先で新たに必要な1部と16 MiB の空きを検査する。
ビルド証跡、再集計表、他の実験や繰り返しの復旧で残した出力の領域は別に確保する。

圧縮後の枠は[保存試験](../../docs/d5a_wm3a_validation.md#形式2の保存試験)に基づく設定値で、
実際の圧縮量は入力や実行結果によって変わる。予備測定で余裕を確認する。
枠を超えた場合は原記録と中断理由を残して次の行の測定前に停止する。
枠を変更するには元の出力を保持し、新しい予定表と別の出力先を使う。
空き容量が限られる場合は全 seed と比較組を保ち、次のように分割できる。
この例は24組、144行で約2.18 GB。分割しても全実験の保存量は別途確認する。

```sh
python3 -B bench/evaluation/comparison.py segment estimate --profile full --worker-cpus 2,4,6,8,10,12,14 \
  --ids tl2 --widths 32 --modes throughput --workloads replace_pair --workers 7
```
