# D5a・WM3a の予定表、実行、検査と再集計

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
  Global Lock は幅共通で32に集約する。TL2、NOrec、2PLSF、Multiverse は32・64。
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
`group-NNNNNN.json` は予定表と組番号に結び付いた行とチェックサム、
`raw-NNNNNN-I.json.zst` は位置 I の入力、応答、状態などの原記録。
`verify` と `summarize` は各行の指定バイナリで原記録を復号・再検査し、行を再生成して照合する。
両側の入力ハッシュと同一ストア内の配置・プログラムを照合する。時間を再測定する必要はない。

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
全条件で segment 18,240行、ordering 26,976行となる。無圧縮上限に復旧用の複製等を加えた
保守的な必要量はそれぞれ約6.87 TB、12.15 TB。実際の圧縮量や実行時間は予備測定で別に確認する。
`--storage-bytes` は予定作成時の上限で、実行前にも空き容量を検査する。
ビルドと他実験の保存領域は別に確保する。例として
`--ids tl2 --widths 32 --modes throughput --workloads replace_pair --workers 7`
のように全 seed と比較組を保ったまま分割できる。分割時にも総保存量を確認する。
