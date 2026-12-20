# 短縮スイートと G05

通常起動で実行できる。M6 の本測定に向けた [HX90 の専用起動・CPU設定・環境記録](hx90.md) は別手順とする。
この短縮スイートは起動元の許可CPUからワーカーを選ぶため、CPU 0 だけに固定したシェルでは2ワーカーを実行できない。

| 設定 | 目的と対象 | 期待行数 |
|---|---|---:|
| [smoke.toml](smoke.toml) | 既存の回帰試験。Global Lock、TL2、NOrec | 120 |
| [smoke-seven.toml](smoke-seven.toml) | 同じ条件で DCTL、DCOTL、2PLSF、Multiverse を加えた比較 | 280 |

設定の違いは `backends` だけ。両方で `read8`、`private-inc`、`hot-inc`、`transfer`、`mixed` を使う。
各負荷にワーカー数1・2、試行上限1・8、seed 11・29 を組み合わせ、計40組を作る。
1組に全対象方式が1行ずつ入り、各行はワーカーあたり1,000要求。命令予算256は
使用する AOT 取引のすべてで最長経路の上限以上になる。
短縮試験は正しさと比較手順の検査に使う。3方式の本測定は[別の計画](../plan/rust_stm_implementation_plan.md#72-実行条件)である。

## 方式ごとの計測条件

NOrec は読取ごとに再検証1回、更新時に再検証1回と強い CAS 2回を上限とする。
どの方式も通常型で実行し、診断用の型は計測に使用しない。

[DCTL](../crates/stm-backends/README.md#dctl) は `dctl-bounded`、
[DCOTL](../crates/stm-backends/README.md#dcotl) は `dcotl-bounded` で選択する。
計測用のワーカーごとに作業領域と ID を開始ゲートの手前で用意する。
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
`build.rs` は Git の HEAD、rustc -vV、ターゲット、CPU 機能と rustflags、
最適化レベル、LTO と codegen-units の環境指定または標準値を記録する。

```sh
set -eu
stamp="$(date +%Y%m%d-%H%M%S)-$$"
audit="results/g05-$stamp"
python3 bench/g05.py collect "$audit"
rg 'measure::execute|bank::.*Call|AttemptState|::(begin|read|write|commit)' "$audit/symbols.txt"
rg 'METERED|run_inner|charge|Attempt::|const K' "$audit/expanded.rs"
```

`collect` は `cargo +stable build --locked --release -p stm-bench` の出力を JSON で受け取る。
Cargo が今回示した実行ファイルが `target/release/stm-bench` と異なれば収集を中止する。
一致した場合は `artifact.json`、実行ファイルと
同じリンクで出力した `target/release/stm-bench.map` を保存する。
`execute` の各単相化について ELF とマップのアドレスとサイズを照合する。
マップだけを削除した場合などに対応が取れなければ、
`touch crates/stm-bench/src/main.rs` で再リンクを促し、新しい保存先で収集し直す。

判定者は次の点を確認し、対象のシンボル名、アドレス範囲、分岐先と根拠を
`$audit/review.md` に書く。重大な疑義があれば承認せず調査する。

1. `tree.txt` の通常依存、`link.map` の入力、`symbols.txt`、`disassembly.txt` に
   参照実装、コンパイラや TIR 実行器が入っていないことを確認する。
2. `expanded.rs` の increment、transfer と read8 の `run`、`run_inner`、`body`
   を追う。予算が K 以上の入口から `METERED=false` に進み、
   各命令の `charge` が定数条件で除去できることを確認する。
3. `disassembly.txt` で各方式の `stm_bench::measure::execute` から、
   インライン化された箇所と呼出先の両方を調べる。入力の取引種別の選択と
   再試行の分岐を特定し、生成本体に TIR の命令ディスパッチがないこと、
   静的予算経路に命令ごとの減算・検査がないことを確認する。
   低予算用の分岐も残っていれば、K と入口の比較から両経路を区別する。
   読書き、CAS、間接呼出の対象、関数サイズ、スタックフレームも記録する。

全7方式について確認する。`private-inc` と `hot-inc` は同じ `increment`、
`mixed` は `read8` と `transfer` を使う。コンパイラが複数の方式で同一の関数を共有する場合は、
同じアドレスに対応するシンボルと各呼出元の両方を確認する。

## 承認したバイナリでの短縮試験

確認が完了したら、同じシェルで次を実行する。設定ごとに新しい出力先を使う。

```sh
python3 bench/g05.py approve "$audit" "$audit/review.md"
for suite in smoke smoke-seven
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

両方で `0 excluded groups`、行数は順に120と280、入力20ファイルに差がないことを確認する。
各行の生成条件・ビルド・プログラム・入力ハッシュは `verify` が再計算した期待値と照合する。
並行実行の成功数や競合数は実際の要求結果から方式ごとに検査する。
性能の大小や方式間の成功数の一致は合否に使わない。

承認時には保存した証跡と現行バイナリの SHA-256 を再照合する。
`run` は実行中の ELF の SHA-256 に対応する承認記録を隣から読み、
`manifest.json` の `g05` に保存する。未承認の診断実行では `null` になる。
両方の `manifest.json` で `g05.result` が `pass` であり、`g05.binary_sha256`、
`g05.hashes["stm-bench"]`、`build.binary_sha256` が上の SHA-256 と一致することを確認する。
照合は誤混入検出用で、署名による認証は行わない。

## 保存形式と再生

- 元設定を `config.toml` に保存し、解決した設定、生成条件、CPU と
  `[K, program_hash]` を `manifest.json` に保存する。混在負荷には
  `read8:<16桁の小文字16進数>;transfer:<同形式>` の SHA-256 を使う。
- `inputs/` は初期配列、ワーカー番号順の要求列を含む空白なしの UTF-8 JSON。
  要求は `Read8` の添字列、`Increment` の添字、`Transfer` の送金元・先・額を持つ。
  ファイル全体の SHA-256 を入力ハッシュとする。手法と試行上限をまたいで
  同じ列を再生し、検証時に生成し直したバイト列と照合する。
  混在負荷は各10件中1件を組内送金にするため10の倍数を指定する。
- 最初の許可 CPU から物理コア単位で1本ずつ選び、各スレッドを固定して確認する。
  物理コア不足時は開始しない。private-inc は32セル間隔で、
  計測対象のストアの実アドレスと各方式のセル配置から専用ラインを検査する。
  周波数は開始前の標本で、未取得時は `null` とする。
- 各 seed の設定順に方式を循環移動する。`run_order` は組内の0始まりの順序。
  別ストアで全入力をウォームアップ後、新しいストアとスレッドで計測する。
  開始ゲート解放から最後の処理終了までを計り、結果と成功ビットは各ワーカーの
  確保済み領域に記録する。要求別の時刻、履歴、診断カウンタは採取しない。
- `runs.jsonl` は1反復1行。`workers/<run_id>.json` にはワーカー別の戻り値、
  試行数、競合数、成功ビット列（下位ビットから順）、終了理由別件数と
  連続上限到達長、最終セル、配置、経過時間を保存する。
  `last_conflicts` は試行上限に達した最後の競合理由に限る。
- 計測終了後に、実行した型から取得した方式 ID、`run_id`、入力ハッシュ、
  ビルド ID、環境 ID を詳細にも記録する。`run_id` は負荷・ワーカー数・seed・試行上限・方式を識別する。
  同じ値を返す方式同士や、同じ方式で seed や試行上限が違う詳細ファイルの取り違えも検査できる。
- `verify` は入力・方式・条件ごとに必要な全行を照合する。詳細の識別情報を期待値と比較し、
  ファイル全体のバイト列から求めた SHA-256 を各行の `details_sha256` と照合する。
  短縮設定に独自のタイムアウトはない。外部中断で書き込めなかった行は欠落、
  `status` が `timeout` の行は異常終了として扱う。
  `summarize` は同じ検査を行い、不一致のあった負荷・ワーカー数・試行上限・seed の組全体を除外して
  `report.md` に件数と理由を残す。設定自体の破損、解析不能な行や
  予定外の ID は両コマンドでエラーとする。`paired.csv` の対 Global Lock 比は
  同一組の有効スループット比で、分母ゼロや基準方式なしは `NA` とする。
  `summary.csv` は有効な seed を等重みとし、昇順に並べた n 件の
  0 始まり位置 `(n-1)p` を線形補間して四分位数と中央値を求める。
  欠測数は有効な組のうち比などを求められない件数で、除外した組を含まない。
  例えば7方式のうち1行が欠けると、その組の7行が集計対象から外れる。
  同じ条件で両 seed を除外した場合も `summary.csv` に各方式の全指標を残す。
  この場合は標本数と欠測数がともに0、中央値・四分位数・四分位範囲が `NA` になる。

以前の記録も含め、再検査・再集計には測定時の `$audit/stm-bench` を使う。
次の操作は集計ファイルを更新し、入力・測定行・ワーカー詳細は保持する。
検査に失敗した場合は元の出力先を保存し、原因を修正して新しい出力先で取り直す。

```sh
for suite in smoke smoke-seven
do
  out="results/$suite-$stamp"
  "$audit/stm-bench" verify "$out"
  "$audit/stm-bench" summarize "$out"
done
```
