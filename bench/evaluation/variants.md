# D5a・WM3a の候補ビルドと G05

[実装計画 §7.11〜7.12](../../plan/archive/rust_stm_implementation_plan.md#711-メモリ順序の最適化の評価)の
比較用バイナリを作る。Linux、Stable Rust、Python 3.11 以降、cargo-expand、
GNU nm・objdump と LLD を使う。以下はリポジトリのルートから実行する。

## 短縮試験

```sh
set -eu
python3 -B -m unittest bench.evaluation.test_variants bench.test_g05
root="results/wm3-$(date +%Y%m%d-%H%M%S)-$$/builds"
script=bench/evaluation/variants.py
python3 -B "$script" build --smoke --out "$root" \
  --ids baseline global tl2 norec dctl dcotl 2plsf-release multiverse
python3 -B "$script" build --smoke --diagnostic --out "$root" --ids baseline global tl2 norec
python3 -B "$script" verify --out "$root" \
  --ids baseline global tl2 norec dctl dcotl 2plsf-release multiverse
python3 -B "$script" verify --diagnostic --out "$root" --ids baseline global tl2 norec
```

`--out` は両方とも同じルートにする。各 `normal/<ID>` と `diagnostic/<ID>` は新規作成する。
両方のビルドでリビジョンと入力ファイルを固定する。一時ディレクトリにローカルの
`git clone --no-checkout --shared` で HEAD を保存し、Cargo.toml、Cargo.lock、crates と
取り込む 2 設定をコピーする。各ビルドには `STM_COMPARISON_ID=<ID>` を渡す。
1 回の起動で指定した候補は
同じ target を使い、各ビルドの前に基準版と突き合わせる。
検査用の Rust モジュールは追加しない。通常の Cargo ビルドは引き続き全方式で SeqCst を使う。
`--smoke` の再実行には `--cache target/wm3a-retry` も指定できる。通常版と診断版の
Cargo 成果物を別々に再利用する。証跡の出力先は再実行のたびに新しくする。

[WM2 の判定と前提](../../verification/weak-memory/README.md#判定と-wm3-への引継ぎ)、
方式別の論証、[パッチ生成器](../../verification/weak-memory/variants/run.py)と現行バックエンドの
ハッシュ一覧を照合する。変更時は適用範囲を再確認してから一覧の固定値を更新する。
旧 WM2 以降に DSL・ホストと書き手 ID の実装が変わったため、旧検査時の全ファイル一致は主張しない。
現行の比較用ビルドは `version32` を追加して両幅を含める。既定幅の変更に伴う再照合では、
WM2 の各候補の公開位置、atomic 操作と順序、版幅ごとの型、固定部と区画の宛先の順序を確認する。
SS-STM は候補に含めない。各方式の証明の適用範囲と、以下の除外条件を維持する。
一度に変更するのは 1 箇所の store だけで、追加フェンスはない。Global Lock は幅共通で、両幅を選ぶ場合は 64 で代表する。
DCTL・DCOTL は 32 ビットだけを比較する。同じ ELF に入る 64 ビットの書き手 ID は
WM2 の判定外で、固定長の計測入口でも拒否する。2PLSF は固定長の `release` に限る。
プール比較と診断は Global Lock・TL2・NOrec に限る。候補は単一ワーカーまたは要求の応答から
次の呼出しに同期を置く引渡しで使う。候補版では方式の違う要求や通常の測定コマンドを拒否する。

### パッケージ名変更時の再照合

旧固定値に一致する `d671e6c` の37ファイルと、変更後の49ファイルを比較した。
今回の固定値は `2dda806748d83ebee54ecb6da19ff313db2b6483e661205b5fa607b61fe66e3e`。
対象は上記のホスト向け比較に限る。ソースとパッチ生成箇所を照合し、次の点を確認した。

- Global Lock は全値の書込み後または取消し時に解放する。NOrec と Multiverse は
  値と必要な履歴を更新した後に偶数の版を公開する。DCTL・DCOTL は値と版を更新してから書き手を公開する。
- TL2 は全書込先をロックして時計を予約し、検証と宛先の確定を済ませてから全値、新版の順に書く。
  同一セルの読書きが各1件の短縮経路も、取得前の版と読取版を照合する。
  2PLSF は通常の待機ありの型で、取得済みの書込権の解放だけを変更する。
- [固定長](../../crates/stm-bench/src/measure.rs)と[区画版](../../crates/stm-bench/src/segment.rs)は
  [引渡し](../../crates/stm-bench/src/ordering.rs)で再試行を含む要求全体を囲む。
  実行制御付きの型、版共有、64ビット atomic のエミュレーション、2PLSF の待機なしの型は対象外とした。

この照合では WM2 のモデル検査と性能測定は再実行していない。旧測定の証跡は測定時の版で再生する。

## 保存内容と再検査

- `manifest.json` に方式・幅・変更箇所、WM2 の記録、リビジョン、ビルドコマンド、
  プロファイル、ELF の `variant-build` が返す条件と `build_id`、全証跡の SHA-256 を保存する。
  `build_id` はバイナリ自身の SHA-256 を含むビルド情報のハッシュで、G05 は別に固定する。
  `verify` はビルド条件の SHA-256 と生成器 ID も返す。
- `inputs.json` はコピー時と変更後の Rust・TOML・ロックファイルの相対パスと SHA-256、
  `candidate.patch` は差分。基準版は空差分。再検査時には現在のファイルから再構成し、
  [ビルドスクリプト](../../crates/stm-bench/build.rs)が ELF に埋め込む `POOL_SOURCE` も照合する。
  記録したコミットを参照でき、検査対象のソースと WM2 記録が同一なら、文書更新後も再検査できる。
- `cargo.jsonl`、`artifact.json`、`stm-bench`、`tree.txt`、`expanded.rs`、`symbols.txt`、
  `link.map`、`disassembly.txt` を保存する。自動検査は通常依存・リンク、生成した予算分岐、
  固定長 9 負荷の実行入口と 2 レイアウト各 5 型の実行入口・計時窓のアドレスを照合する。
  共通の生成元は同一のため、取引の展開結果は同じ起動内で共有する。
- `--smoke` は release の最適化レベル 1、コード生成単位 256、差分ビルド有効。
  逆アセンブリは照合した入口付近だけを保存する。呼出先全体や拡張経路、命令選択は未審査。
  自動検査後の G05 は `smoke` で、このプロファイルに本測定用の承認は発行できない。

## 本測定前の審査

別の出力先へ上と同じ手順で `--smoke` を外してビルドする。通常版のコマンドは
`cargo +stable build --release --locked -p stm-bench --features pool-evaluation,version32 --message-format=json-render-diagnostics`、
診断版は機能に `diagnostic` を加える。全逆アセンブリを保存する。

[通常の G05 審査](../README.md#証跡の収集と判定)に加え、各版で
`measure::execute*` と `segment::execute` の呼出先、`segment::growth` の拡張・取消し、
計時窓と同期位置を追う。取引本体に TIR の命令ディスパッチがなく、静的予算の経路が
命令別の予算検査を通らないことを確認する。候補は該当する公開操作までの分岐、生成された命令列、
基準版との差を記録する。共有された関数・インライン化された処理は呼出元を併記する。
版ごとに判定根拠と ELF の SHA-256 を該当ディレクトリの `review.md` に保存し、
合格を確認した版だけを承認する。以下は通常版の基準と TL2 の例。

```sh
python3 -B bench/evaluation/variants.py approve --out "$root" --ids baseline tl2
```

`g05.json` がレビューと証跡に一致する版を `pass` とする。承認後に予定表を作り直す。
この判定は弱メモリ下の安全性を証明するものではない。
