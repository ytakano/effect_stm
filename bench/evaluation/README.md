# I19 一括更新の測定

以下は旧プロトコル v1 の再現手順。[STAMP の本実験](../stamp/README.md)は専用の CLI を使う。
[個別計時の比較と時計検査](clock.md)は別の CLI で実行し、予定表を共用しない。

D5a・WM3a の実行手順は[候補ビルド](variants.md)と[固定長・区画版、メモリ順序の比較](comparison.md)を参照。

[主評価の仕様](../../plan/archive/controlled_evaluation.md)と[通常起動での検証記録](../../docs/validation/controlled.md)を参照。
Linux で `stm-bench controlled` を使う。計測用の通常版には `explicit-layout`、診断版には
`explicit-layout,diagnostic` を指定する。両者とも64ビット版の7方式を使う。
[固定9負荷の形式8](../README.md)のコマンドと出力先は分ける。
測定記録は `controlled-v3`。実験の軸は従来どおり。書き手 ID の設定は
[主評価](main.toml)の `[stm]` と[短縮設定](smoke.toml)のトップレベルで `version_bits = 64` と `writer_id_bits = 64` に固定する。
予熱と本番で各ワーカーの作業領域を別々に数える。
予定表と保存行の `job.writer_id_bits` および集計表の `writer_id_bits` は DCTL・DCOTL で64、
ほかの方式で `null`（CSV は `NA`）。幅の異なる計画は再開・集計できない。
旧形式の再生には測定時のバイナリを使う。

## 通常起動での短縮試験

リポジトリのルートから実行する。2物理コア以上、64バイトのキャッシュライン、プロセスの
仮想領域をロックできる `RLIMIT_MEMLOCK` が必要。出力先の親を用意し、各コマンドに新しいディレクトリを渡す。

```sh
set -eu
cargo +stable build --locked --release -p stm-bench --features explicit-layout --target-dir target/controlled
cargo +stable build --locked --release -p stm-bench --features explicit-layout,diagnostic --target-dir target/controlled-diagnostic
root=$(mktemp -d target/i19.XXXXXXXX)
bin=target/controlled/release/stm-bench
diag=target/controlled-diagnostic/release/stm-bench
for mode in throughput latency diagnostic
do
    runner=$bin
    if [ "$mode" = diagnostic ]; then runner=$diag; fi
    "$runner" controlled plan --config bench/evaluation/smoke.toml --mode "$mode" --out "$root/$mode-plan"
    "$runner" controlled verify-plan "$root/$mode-plan"
    "$runner" controlled run --plan "$root/$mode-plan" --out "$root/$mode"
    "$runner" controlled verify "$root/$mode"
done
"$bin" controlled summarize "$root/throughput" "$root/latency" "$root/diagnostic" --out "$root/tables"
```

[短縮設定](smoke.toml)は seed 101、各ワーカー16要求。1・2人、非重複6条件、重複6条件、
長さの追加18条件で、診断を含む各モード30組 × 16行。手順の検査用であり、性能の判断には使わない。
別の seed を試す場合も同じ条件の要求数を統一する。短縮用の要求数は2〜1,024の偶数とする。

再開時は元データを保持し、次のように新しい出力先を指定する。処理率の例を示す。

```sh
"$bin" controlled resume "$root/throughput" --out "$root/recovered"
"$bin" controlled verify "$root/recovered"
```

`plan.json` は設定、環境、ビルド、入力ハッシュ、実行順、資源見積もり、重複の統計を持つ。
`overlaps` の `cells` と `nonempty` は W–W、W–R、R–W、R–R の順で、分母は `pairs`。
方向はワーカー番号の小さい側から見たもの。1人では分母が0となり、割合は定義しない。
`run.json` は予定表の識別子、再開元、取り直しの理由を持つ。各組の `00.json.zst` から `15.json.zst` は
予定順の測定記録。各行は単一の Zstandard フレームで、`complete.json` に圧縮前後の長さと SHA-256 を記録する。
遅延はワーカー・終了理由ごとに整数 ns を昇順に並べ、先頭は絶対値、以降は前の値との差を度数と組にする。
0 ns も保持する。展開時には差分の加算、度数の合計、終了理由別の件数を検査する。
`resume` は成立した組を検査してコピーし、未完了・破損した組を16行とも取り直す。
`verify` は不成立の組があれば失敗する。`summarize` はその組を除外して理由を残す。
同じ実装・配置の結果をまとめ、重複した組、異なる件数や同一 seed の入力不一致を拒否する。

- `paired.csv` は各 seed の実装別の結果と、各 Mutex に対する比と差を収録する。
- `summary.csv` は有効数、欠測数、処理率と遅延で共通の seed 数、四分位点、四分位範囲を示す。
- `report.md` は除外理由、計測区間の合計時間、整数 ns を絶対値で表した行本体の JSON 長、処理率比の中央値が1をまたぐ隣接条件を示す。
  圧縮ファイルの大きさは `complete.json` の各行の `compression.compressed_bytes` を使う。
- 診断の `read_slots` と `write_slots` は試行ごとに成功した SPI 操作の異なるセル数の合計。
  競合の原因を特定できない場合は `unknown` とする。時間は ns 単位。分割 Mutex の保持時間は各ロックの合計で、重複区間も含む。
- 正常時に要求列や戻り値を保存しない。異常を検出した行の `NN.anomaly.json.zst` だけに調査用の入力と記録済みの応答を残す。
  後日の再検査で復元できるのは入力、件数、理由別の遅延分布と集計値である。

## 保存容量の見積もり

```sh
target/controlled/release/stm-bench controlled estimate --config bench/evaluation/main.toml --stage main --mode latency
```

`pilot`・`length`・`main` と各モードで実行する。校正前の `length`・`main` は追加配置あり、各ワーカー10万要求の例。
校正後は `estimate` と `plan` に同じ `--calibration FILE` を渡す。
圧縮後の行上限は処理率と診断が16 KiB、遅延が既定128 KiB。
遅延では両コマンドに `--latency-row-bytes N` を指定できる。超過時は当該行を残して停止する。
分布を丸めず、上限と空き容量を見直して新しい予定表を作る。
[予約額の内訳と実測](../../docs/validation/evaluation_storage.md)を参照。

## 記録経路と復旧の検査

`python3 bench/evaluation/check.py "$root/check" --audit` は3モードの短縮試験を実施する。
短縮試験には Linux、zstd と GNU time が必要。監査時は glibc、C コンパイラ、strace と子プロセスの追跡権限も必要。
[検査用ライブラリ](recording.c)を短縮試験のプロセスにだけ読み込み、各行の2回の
`getrusage(RUSAGE_SELF)` の間に全スレッドのアロケータ呼び出しとファイル・記述子・マッピング操作がないか確認する。
`--audit` を省けば追跡を省略する。どちらも欠落、行の取り違え、重複、保存中断、常駐失敗、ページフォルト、
再開後の検査、再集計表の一致を検査する。専用起動での測定に追跡や障害注入を持ち込まない。

## 予備測定から本測定へ

[通常版と診断版の G05 手順](../README.md#証跡の収集と判定)の `collect` と `approve` にそれぞれ
`--controlled` を追加する。診断版は `--diagnostic` も付ける。証跡の対象は一括更新9取引と、通常版は時計比較用の SS-STM を含む10実装、診断版は9実装。
両ビルドで `Engine::execute`、ロック内の更新、計算と戻り値の依存、`Output::execute` の時刻取得位置と専用配列への格納を調べる。
承認後に同じバイナリで予定表を作り直す。

[専用起動と環境検査](../hx90.md)を行い、短縮例の `plan` に
`--config bench/evaluation/main.toml --stage STAGE --control-cpu 0 --worker-cpus 2,4,6,8,10,12,14 --storage-bytes BYTES`
を指定する。実機の CPU 配置は事前に確認する。各段階・モードで出力先を分ける。
`BYTES` はこの予定表に割り当てる保存上限。出力の2回分、異常行の記録、管理領域を含む見積もりを検査する。
別の予定表や G05、集計表、過去の失敗分を含む実験全体の空き容量も事前に確認する。

1. `pilot` は第1・2段階を seed 101〜104、各ワーカー10万要求で実行する。処理率を含めて
   `summarize` し、`calibration.json` の追加配置と件数候補を得る。
   `version_bits` と `writer_id_bits` がともに64の校正結果を使う。旧形式は再校正する。
2. `length` は `--calibration FILE` にそのファイルを渡し、取引長の追加条件を同じ予備 seed で実行する。
   `pilot` と `length` の結果をまとめて再集計する。件数候補は有効な処理率測定の経過時間の中央値が
   約1秒になるよう丸め、50%共有では偶数にする。予測時間は計測区間の線形換算である。
3. 必要な RAM、常駐上限、遅延標本数、保存量、時間、除外理由を確認し、採用した件数と根拠を記録する。
   `main` は凍結済みの全条件の `--calibration FILE` を使い、seed 1〜16 で実行する。
   通常モードは各48〜54条件、診断は30または36条件。全条件の件数がそろわない場合は開始できない。

`max_memory` は入力・結果・集計・スタックなどの RAM 見積もり。ロック対象の仮想領域は
スレッド準備後に別途 `VmSize` で検査してから `mlockall(MCL_CURRENT)` を行う。
`run` は専用測定の G05 証跡、SMT 無効、CPU 配置を確認する。周波数、隔離、割り込みや温度の確認は
HX90 の環境記録手順に従う。
