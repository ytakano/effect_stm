# RQ1 生成コードと手書き Rust の比較

[実装計画第7.2節](../../plan/archive/rust_stm_implementation_plan.md#72-実行条件)の M6-3b では、
同一の TL2 で取引本体を切り替え、要求ごとの結果を照合する。
[固定設定](../codegen.toml)は1ワーカー、試行上限1、64ビット、`SeqCst`、外部バックオフなし。
1,024セル、書込容量8、読取容量は送金16、拡張4負荷17。予算256は全取引の K 以上である。

## ビルドと短縮試験

Linux でリポジトリのルートから実行する。既存の計測バイナリとビルド先を分ける。
`codegen-evaluation` を単独で指定する。診断・32ビット・明示レイアウトの混在は拒否される。

```sh
set -eu
cargo +stable test --locked -p stm-bench --features codegen-evaluation \
  --target-dir target/codegen --bin stm-bench codegen::
python3 -B -m unittest bench.test_g05
root="results/rq1-$(date +%Y%m%d-%H%M%S)-$$"
mkdir -p "$root"
python3 -B bench/g05.py collect --codegen "$root/g05"
bin=target/codegen/release/stm-bench
sha256sum "$bin"
```

[通常の G05 審査](../README.md#証跡の収集と判定)に加え、`expanded.rs` 末尾の比較用7取引を確認する。
[ビルド処理](../../crates/stm-bench/build/codegen.rs)は通常の共有状態 DSL をコンパイルし、
生成された試行ループの呼出先を[手書き本体](../../crates/stm-bench/src/codegen/bodies/handwritten.rs)に
切り替えた経路を同じ非公開モジュールに加える。各取引の K、ログ上限とプログラムハッシュを通常版と照合する。
`run_handwritten` は予算が不足すると生成版の従量経路に戻る。通常のマクロと公開 API は従来どおり使える。

`symbols.txt`、`link.map`、`disassembly.txt` で `codegen::engine::execute_*` の10入口と呼出先を追う。
両側とも対応する本体へ直接進むこと、低予算用の検査との区別、残る算術・添字検査と読書き、
ロック取得、時計呼出しの位置、スタックフレームを確認する。最適化で共有された命令列があれば呼出元も記録する。
実行時依存にコンパイラ・参照実装がないことを確認する。判定根拠と ELF の SHA-256 を
`$root/g05/review.md` に保存し、合格したバイナリで以下を実行する。

```sh
python3 -B bench/g05.py approve --codegen "$root/g05" "$root/g05/review.md"
for stage in transfer smoke
do
  "$bin" codegen plan --config bench/codegen.toml --stage "$stage" --out "$root/$stage-plan"
  "$bin" codegen verify-plan "$root/$stage-plan"
  "$bin" codegen run --plan "$root/$stage-plan" --out "$root/$stage-run"
  "$bin" codegen verify "$root/$stage-run"
  "$bin" codegen summarize "$root/$stage-run" --out "$root/$stage-tables"
  "$bin" codegen summarize "$root/$stage-run" --out "$root/$stage-replay"
  diff -r "$root/$stage-tables" "$root/$stage-replay"
done
python3 -B bench/codegen_recovery.py "$root/smoke-run" "$root/recovery"
```

`transfer` は送金 seed 1 の1対、`smoke` は全5負荷 × seed 1〜12の60対。どちらも各本体1,000要求。
奇数 seed は生成版、偶数は手書き版を先に実行する。未承認でも開発用の短縮実行はできる。
承認状態が変わったら予定表を作り直す。短縮試験の時間比は性能判定に使わない。

## 計時と照合

両側に同じ入力列と初期状態を与える。固定したワーカーで別ストアを使って全要求を予熱する。
新しいストア、作業領域と結果配列を準備した後、要求ループ全体を1回計時する。
計時には `bind`、試行、結果の記録が入る。入力生成、スレッド作成、予熱、初期化、最終状態の取出し、
検査、ファイル出力は計時外とする。計時中は要求別に時計を読まない。

[逐次モデル](../../crates/stm-bench/src/codegen/engine/model.rs)は通常の配列に要求を順に適用する。
固定入力ではキューの挿入と取出しが各2要求に1回ずつあり、空・満杯は生じない。全要求が1試行で成功し、
競合数0、操作順、戻り値、未使用セルを含む最終状態がモデルと一致することを両側で検査する。
異常入力、競合、容量不足は短縮測定とは別の単体試験で扱う。

## 記録の再生と復旧

`plan.json` の `codegen-v1` は固定9負荷から独立した形式で、元設定、実行条件、ビルド、
G05、2種類の本体のソース SHA-256、取引仕様と入力ハッシュ、対ごとの順序を保持する。
生成側は7取引の名前と生成本体のトークン列、手書き側は7取引を収めたファイル全体をハッシュ化する。
結果の `pair-NN/` には `input.json`、実行順の `0.json` と `1.json`、両行のハッシュを持つ
`complete.json` を保存する。各行に全要求の結果と全セルが入る。計測失敗時は `failed.txt` に理由を残す。

- `verify` は不正な対が一つでもあれば失敗する。予定表や実行全体を特定できないときは集計・復旧も中止する。
- `summarize` は片側欠落、重複、破損、取引や本体の取り違え、結果不一致を対単位で除外する。
  `paired.csv` に総時間、1要求あたりの時間とその比（生成版 ÷ 手書き版）、除外理由を出す。
  `summary.csv` は有効な対を等重みとし、各側の1要求あたりの時間と、対ごとに計算した比の
  第1四分位数・中央値・第3四分位数を線形補間で求める。比が1を超えれば生成側が遅い。
  標本なしや分母ゼロは `NA` とする。経過時間ゼロの測定行は検査で除外する。
  `report.md` には実験条件、件数、中央値、除外理由を残す。
- `"$bin" codegen resume "$root/smoke-run" --out "$root/recovered"` は正常な対をコピーし、
  不成立の対だけを両側とも取り直す。元データを保持し、`run.json` に再開元と取り直し理由を記録する。
  出力先は入力ツリー外の未使用ディレクトリを指定する。検査、再集計、復旧には測定時の ELF を使う。
- [復旧試験](../codegen_recovery.py)は正常な短縮結果のコピーに欠落、余分なファイル、両側の交換、
  破損、完了記録の欠落を注入する。途中の `5 invalid pairs` は期待する検査失敗である。

## 専用起動での本測定

M6-3e で[HX90 の環境検査](../hx90.md)と確定版の G05 を終えてから、`--stage full`、
`--control-cpu 0 --worker-cpus 2`（配置例）、`--storage-bytes 6000000000`（上限例）で予定表を作る。
本測定では各本体10万要求、60対・120行。実行時に SMT 無効、CPU 配置、G05 と証跡を再検査する。
予定表の容量は初回と復旧1回の2出力分と管理領域を含む。再開時には追加1出力分の空きを確認する。
この上限は予定表単位の見積もりであり、複数回の復旧で保持する旧世代、別管理の G05 証跡とバイナリ、
他実験の容量は別途見込む。コード・スタックの比較は [M6-3c の計測](resources/README.md)を併用する。
