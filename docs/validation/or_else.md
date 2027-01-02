# `or_else` の検証と測定

以下の記録では `version64` で両幅を有効にした。現行版で両幅を再検査するときは `version32` を追加する。

[利用例](../user/or_else.md)と[仕様の OE1〜OE5](../../plan/archive/or_else.md#6-処理量と実装順)に対応する。
固定長・区画版の全7方式を検査した。Global Lock を1型、その他の6方式を版数幅32・64ビットの各2型と数え、計13型とする。
DCTL・DCOTL の書き手 ID は版数と同じ幅。共有値、版、ロックのメモリ順序は既存の `SeqCst` を維持した。

## 何を検査したか

| 対象 | 検査方法 |
|---|---|
| OE1　構文と検証 | [コンパイラ](../../crates/stm-compiler/tests/or_else.rs)と[手書き TIR](../../crates/stm-ir/tests/or_else.rs)で、枝を越える参照・脱出、型不一致、未実行枝の不正な操作、命令数・予算・ログ上限、ハッシュを確認。[参照実行](../../crates/stm-reference/tests/or_else.rs)は論理状態を複製して戻す |
| OE2　書込ログ | [方式別試験](../../crates/stm-backends/src/branch_tests.rs)で上書き、追加、入れ子、長さ0、満杯、退避先不足、不正な復元、終了後の再利用を確認。[コンテナの退避](../../crates/stm/src/containers/branch.rs)では領域と初期空き数も照合 |
| OE3　コード生成 | [固定長試験](../../crates/stm-conformance/tests/or_else.rs)で `run` と `run_metered` を参照実行と比較し、戻り値、失敗理由、全セル、ログ、予算境界を確認。試験用方式で前処理と両枝の読書き・確定準備に競合を入れ、上限1と2で再実行の開始位置を照合 |
| OE4　区画と待機 | [区画試験](../../crates/stm-conformance/tests/or_else_wait/growth.rs)で仮確保・解放後の全語を直接実行と照合。[待機試験](../../crates/stm-conformance/tests/or_else_wait.rs)で中止直前の依存セルを直接読み取り、通知・再確認・解除・再利用を検査 |
| OE5　履歴と資源 | 中止した試行を含む接頭辞を逐次再生し、不正履歴を検出。直接判定、選択式、入れ子、連続した式で命令上限、時間、スタック、型サイズを比較。既存負荷の展開と機械語を照合 |

`or_else` のない取引は [`BranchWrites` 境界なしで実行できる](../../crates/stm-conformance/tests/visibility.rs)。
同じモジュールで選択式を使う取引を未対応の試行型で実行すると E0277 になる。
`pub store` と `explicit-layout` の `pub layout` では2ブロックの新構文を拒否する。

### 待機と区画管理

- 左右の片方だけ、両方、両方で同じセル、入口だけの共有読取を区別した。自己書込の読戻しだけ、
  区画表の開始時検査だけなら `EmptyReadSet`。右で読取枠が不足すると `ReadFull` で終了する。
- 登録前、登録直後、休止直前、休止後の4か所で左または右だけを更新した。13型 × 2配置 × 4か所 × 2側の208通り。
  別に Global Lock では、登録後の再確認で2回目の中止処理がロックを解放してから戻るまでの間に更新を挟んだ。
  固定長・区画版の左右各1通りで、3試行、条件未成立2回、再投入2回、休止0回を確認した。
- 左の仮書込みを破棄し、右が成功しても取引全体の最終書込ログが空なら他の待機者に通知しない。
  式の前後に書込みが残れば、コミット成功後に通知する。非同期の再開でも左を優先する。
  待機中に空区画を回収し、再公開した区画の値を再開後に取り出せる。
- 固定部と区画のリンク、世代、空き管理語も比較した。拡張可能な主領域の不足だけが `shortage` に残り、
  左では必要数1、右では2を観測した。固定リストは通常、宣言容量で先に `Full` になる。
  固定部の空きノード不足は [Global Lock の初期状態を変える試験用ラッパー](../../crates/stm-conformance/tests/or_else_wait/image.rs)
  で作り、`PoolExhausted` で終了して区画追加も右への切替も起きないことを確認した。

### 途中の観測を含む履歴

[逐次再生](../../crates/stm-conformance/tests/opacity/replay.rs)は分岐の入口で候補状態を複製し、復元で書込みの効果だけを戻す。
左で読んだ値も時系列に沿って検査する。[対照試験](../../crates/stm-conformance/tests/opacity/history.rs)では、
一括追加の前の左と追加後の右を読む履歴、左の上書きが右へ漏れる履歴を拒否した。
[待機の検査器](../../crates/stm-conformance/tests/retry_history/oracle.rs)は中止完了、登録、起床、次の試行を別々に記録した履歴を検査する。

以下は `model,version64` の1回分。2ワーカーでどちらを先に動かすかを変え、
相手へ交代する境界を順にずらした。固定長の入れ子は[明示中止の有無](../../crates/stm-conformance/tests/opacity/shared.rs)も変えた。
[待機を伴う2キュー](../../crates/stm-conformance/tests/retry_history.rs)では、発行側が両方、左だけ、右だけに追加する。
消費側の試行上限は1。同一 tick で読取競合が起こり得る DCTL・DCOTL は上限2でも検査した。

| 対象 | 実行列 | 検査した接頭辞 |
|---|---:|---:|
| 固定長の入れ子 | 988 | 41,560 |
| 待機を伴う固定長 | 4,863 | 566,357 |
| 待機を伴う区画版 | 13,860 | 5,278,239 |

待機の2行は計18,723列。両方への追加が8,005列、左だけと右だけが各5,359列。
再開した7,724列のうち5,660列で取得に成功した。同一 tick の競合を上限1で打ち切る場合も含めて検査した。
途中交代は最大1回。固定長の入れ子では成功した読書きの境界で、待機を伴う試験では
アトミック操作を含む各事象の境界で交代した。任意の割込み順や全実行の証明は含まない。

## 検査を再現する

Stable Rust 1.99.1、Edition 2024 を使い、ワークスペースのルートで実行した。
[共通検査](../../plan/archive/rust_stm_implementation_plan.md#93-ciと測定のコマンド仕様)、
[方式・版幅ごとの検査](../../crates/stm-conformance/README.md#版幅ごとの回帰試験)に加え、
次のコマンドで機能に絞って確認できる。

```sh
cargo +stable test --locked -p stm-compiler -p stm-ir -p stm-reference --test or_else
cargo +stable test --locked -p stm-conformance --doc -- or_else
cargo +stable test --locked -p stm-conformance --features version64 --test or_else --test or_else_wait
cargo +stable test --locked --release -p stm-conformance --features version64 --test or_else --test or_else_wait
cargo +stable test --locked -p stm-conformance --features model,version64 \
  --test opacity --test retry_history -- or_else --skip exhaustive_ --nocapture
```

`model` 有効時に [`trim_history`](../../crates/stm-conformance/trim_history.md#試験と再生) も対象にする場合は
`-- --skip exhaustive_ --skip explore::` で長時間の探索を両方とも除く。履歴表に区画回収の探索結果は含めていない。

`cargo +stable test --workspace --locked` は1,232件に合格した。rustfmt と全ターゲット・全機能の Clippy も通過した。
既定と `version64` の差分試験は debug・release とも各129件に合格した。
`opacity` の通常試験は `model` で96件、`model,version64` で98件、`retry_history` はそれぞれ6件に合格した。
各方式単独と全方式の計8構成を両版幅で試験し、両ターゲット向けに計32回ビルドした。
`stm-workloads` と全方式を組み合わせたターゲット検査では `explicit-layout` の有無も変え、
通常依存にコンパイラや参照実装が入らないことを確認した。

## 処理量と領域の見積もり

N を最大セル数、R と W をログ容量、P をワーカー数、A を1要求の試行上限、B を待機時の再投入上限とする。
選択式 i の入口で実際に有効な書込数を pᵢ、同じ位置の静的上限を Sᵢ とする。
`pᵢ ≤ min(W, Sᵢ)` で、同じセルへの重複書込みは1件になる。

- [共通ログ](../../crates/stm-spi/src/log.rs)は pᵢ 語を1回保存し、0〜2回復元する。各回の時間は O(1+pᵢ)。
  追加した項目を捨てる操作は長さの更新だけで済む。退避配列の初期化も含めた追加時間は、
  実行した選択式について O(Σ(1+Sᵢ))。保存・復元そのものにログ探索、共有読取、CAS はない。
- 破棄した枝も含む命令費用を I、読書き回数を r、w とすると、ログ操作を含む本体の時間は
  O(I + r(R+W) + wW + Σ(1+Sᵢ))。このほかに[方式別](../../crates/stm-backends/README.md)の開始、
  再検証、確定または中止がある。左の読取も再検証に残る。Global Lock のロックや 2PLSF の読取権は
  右の実行中も保持するため、競合機会と保持時間が増え得る。
- これらを含む1試行の上限を T とすれば1要求は O(AT)。待機時の利用者試行は最大 (B+1)A 回。
  切替だけで試行を消費しない。登録表の費用は[選択的起床の検証記録](selective_wakeup.md#処理量の上限)を参照。
  休止時間と区画管理の費用はこの上限に含めない。
- N セルの共有ストアと待機表に選択式専用の領域は増えない。ログは全ワーカー合計 O(P(R+W+1))。
  1ワーカーの論理的な退避は同時に生きる式の Σ(14+Sᵢ) 語の最大で、[検証器](../../crates/stm-ir/src/containers/verify.rs)が
  `TEMP_WORDS` に含める。小さい W を指定しても生成された配列の長さは Sᵢ。退避配列は待機中のハンドルに残らない。
  履歴検査に限り、深さ d で O(dN) の複製を使い、入口と復元で各 O(N) の処理をする。

## ホストでの実測

[共通の4取引](../../verification/or-else/jobs.rs)は入口で異なる2セルを書くか、どちらも書かない。
選択式の最初の退避時に p=2=S または p=0<S となる。左成功では両方の条件が成立し、右成功では右だけが成立する。
両側未成立では `WouldBlock` を返す。いずれも1試行、競合0、命令予算 K とした。

- `direct` は先に左の条件を調べ、成立したときだけ左の2セルを書く。
- `choice` は左で2セルを書いてから条件を調べる。入口に同じセルの書込みがあれば上書きする。
  右では復元後の値を読んで計算する。結果と全セルは `direct` と同じになる。
- `nested` と `sequential` は2セルを書いて巻き戻す選択式をもう1つ実行する。前者は外側の左枝、
  後者は外側の入口の直前に置く。2つの退避が同時に生きる場合は `TEMP_WORDS` が16語増える。

Linux 6.8.0、AMD Ryzen 9 5900HX、rustc 1.99.1、LLVM 23.1.1 の release ビルドを用いた。
[ホスト用プログラム](../../crates/stm-conformance/examples/or_else_cost.rs)は13型 × 2配置 × 4取引 × 2通りの入口 × 3経路の624条件を実行する。
区画版はリスト用に1区画を公開し、取引中は区画表とスカラーだけを扱う。実際のノード操作は OE4 と履歴試験で検査した。

`store` と `context` はオブジェクトのサイズ、`budget_bytes` は区画版の構築に指定した初期予算。単位はバイト。
`K`、`R`、`W`、`TEMP_WORDS` は取引ごとの上限で、生成する既定の作業領域はモジュール全体の最大値を取る。
ここでは固定長で R=5、区画版で R=7、いずれも W=4。各配置・型でストアと作業領域のサイズは4取引とも一致した。

時間は **左成功 / 右成功 / 両側未成立** の順で、単位は1要求当たり ns。
CPU 2 に固定した単一ワーカーで、各条件のウォームアップ1回後に `bind`、`run`、報告全体の検査を1万回繰り返した。
各条件で5回の平均所要時間の中央値を取り、さらに13型の中央値を示した。
`stack` は各行78条件での高水位の最小〜最大バイトで、時間とは別の実行で測った。

| layout | store | context | budget_bytes |
|---|---:|---:|---:|
| fixed | 24–392 | 160–312 | 0–0 |
| segmented | 368–1752 | 192–376 | 428–2172 |

| layout | case | K | R | W | TEMP_WORDS | stack | p=0 left/right/blocked (ns) | p=2 left/right/blocked (ns) |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| fixed | direct | 27 | 4 | 4 | 80 | 384–536 | 33.8 / 35.8 / 28.9 | 40.5 / 42.2 / 30.1 |
| fixed | choice | 36 | 4 | 4 | 98 | 416–568 | 34.1 / 38.8 / 32.0 | 45.5 / 54.6 / 36.4 |
| fixed | nested | 52 | 5 | 4 | 122 | 416–600 | 46.5 / 50.2 / 42.3 | 53.9 / 58.8 / 45.3 |
| fixed | sequential | 52 | 5 | 4 | 106 | 448–624 | 45.7 / 48.7 / 40.9 | 54.1 / 63.4 / 50.5 |
| segmented | direct | 27 | 5 | 4 | 80 | 536–1320 | 77.6 / 77.1 / 50.6 | 89.7 / 91.3 / 52.8 |
| segmented | choice | 36 | 5 | 4 | 98 | 552–1320 | 78.6 / 82.5 / 57.4 | 101.9 / 107.9 / 74.1 |
| segmented | nested | 52 | 7 | 4 | 122 | 600–1368 | 95.4 / 93.8 / 69.3 | 109.0 / 114.3 / 73.6 |
| segmented | sequential | 52 | 7 | 4 | 106 | 600–1384 | 97.6 / 97.1 / 72.9 | 109.4 / 116.0 / 73.1 |

固定長の右成功で p=2 のとき、直接判定が42.2 ns、選択式が54.6 ns だった。
後者には左の仮書込み、条件判定、復元、補助関数の命令も含む。差からコピー単体の時間は求められない。
周波数は固定せず、CPU を専有していない。5回の最大値が最小値の1.2倍を超えたのは624条件中90条件で、最大は2.11倍だった。
短い単一ワーカー試験なので、並行時の処理率や方式間の優劣は評価できない。

[GDB 15.1 用スクリプト](../../verification/or-else/host.gdb)はウォームアップ後の `bind` と `run` を各条件1回ずつ囲み、
16 KiB の塗りつぶし領域とマーカーの戻りアドレス8バイトから高水位を求めた。
区間内の Rust の `alloc`、`alloc_zeroed`、`realloc`、`dealloc` の呼出しは624条件すべてで0回。
区間外では確保1,249回、ゼロ初期化付き確保0回、再確保312回、解放1,250回を検出した。

経路ごとに分けると次の範囲となる。各区分は13型の最小〜最大バイトで、並び順は時間の表と同じ。
区画版の `choice` では成功時の832〜1,320バイトに対し、両側未成立時は552〜784バイトだった。

| layout | case | p=0 left/right/blocked stack (B) | p=2 left/right/blocked stack (B) |
|---|---|---:|---:|
| fixed | direct | 400–536 / 400–512 / 384–448 | 400–536 / 400–536 / 384–448 |
| fixed | choice | 432–568 / 432–560 / 416–512 | 432–568 / 432–568 / 416–512 |
| fixed | nested | 416–600 / 416–576 / 416–496 | 416–600 / 416–600 / 416–496 |
| fixed | sequential | 448–624 / 448–592 / 448–528 | 448–624 / 448–624 / 448–528 |
| segmented | direct | 816–1320 / 816–1320 / 536–784 | 816–1320 / 816–1320 / 536–784 |
| segmented | choice | 832–1320 / 832–1320 / 552–784 | 832–1320 / 832–1320 / 552–784 |
| segmented | nested | 880–1368 / 880–1368 / 600–848 | 880–1368 / 880–1368 / 600–848 |
| segmented | sequential | 880–1384 / 880–1384 / 600–848 | 880–1384 / 880–1384 / 600–848 |

### ホスト測定の再現

Linux x86_64 で GDB による子プロセスの追跡が可能な環境を使う。CPU 番号は実行可能なものを選ぶ。
[集計スクリプト](../../verification/or-else/summarize.py)で全条件の順序、件数、型サイズ、上限、反復回数を照合してから中央値を求める。

```sh
set -eu
out=$(mktemp -d)
cargo +stable build --locked --release -p stm-conformance --features version32 --example or_else_cost
bin=target/release/examples/or_else_cost
LC_ALL=C gdb -nx -batch -x verification/or-else/host.gdb --args "$bin" --probe > "$out/host-gdb.log"
for i in 1 2 3 4 5
do
  taskset -c 2 "$bin" 10000 > "$out/cost-$i.txt"
done
python3 -B verification/or-else/summarize.py "$out/host-gdb.log" "$out"/cost-*.txt
```

## QEMU での実測

[検査スクリプト](../../verification/or-else/verify.py)は Stable の `x86_64-unknown-none`、`aarch64-unknown-none`、
Clang、LLD、LLVM のツールと QEMU 8.2.2 を使う。TCG の pc / qemu64 と virt / cortex-a53 で確認した。
[固定長の計測用プログラム](../../verification/or-else/probe.rs)を対象とし、各取引と版数幅を別々にリンクした。

```sh
python3 -B verification/or-else/verify.py
```

各欄は **ELF の `.text` バイト数 / スタック高水位の最小〜最大バイト**。
1つの ELF で7方式 × 2通りの入口 × 3経路を実行し、16個の ELF で計672条件を検査した。
戻り値、試行数、競合数、不足報告、最終状態、ストアと作業領域のサイズを確認した。
2回のビルドと実行で表の値と各条件の観測値が一致した。

| ターゲット | 版数幅 | direct | choice | nested | sequential |
|---|---:|---:|---:|---:|---:|
| x86_64 | 32 | 46,053 / 336–848 | 47,141 / 352–832 | 56,005 / 368–832 | 52,069 / 352–832 |
| x86_64 | 64 | 48,725 / 336–928 | 49,205 / 352–928 | 58,389 / 368–960 | 54,821 / 352–960 |
| AArch64 | 32 | 46,204 / 372–848 | 48,020 / 384–848 | 54,476 / 400–848 | 54,280 / 384–848 |
| AArch64 | 64 | 46,116 / 384–1040 | 47,880 / 400–1040 | 53,864 / 400–1040 | 53,476 / 400–1024 |

QEMU の高水位にはストアと作業領域の構築、1要求、値の回収と検査を含む。
`.text` は Rust 側の検査コードを含む。起動処理は[別のセクション `.boot`](../../verification/floating-point/probe.ld) にある。
リンク後に未解決シンボルやヒープ確保、コンパイラ、参照実装への依存がないことを確認した。
ホストと QEMU の塗りつぶし方式では、確保されても書かれない領域や元と同じ値で上書きされた箇所を検出できない。
これらの実測値は最悪時の上限を保証しない。物理機上の割込み、スケジューラ、処理時間は今回の対象外。

## 既存取引への影響

統合前の `6139299` と `stm-workloads` の `cargo +stable expand --locked -p stm-workloads --lib` 出力を
既定と `--all-features` の2構成で比較した。`PROGRAM_HASH` の定義はそれぞれ109件・694件。
展開結果がバイト単位で一致し、既存の生成コード、予算、ログ上限に変化はなかった。

[ベンチマークの実行経路検査 G05](../../bench/README.md#証跡の収集と判定)は、実行時コードと生成器を実装した後の
`14181f6` で4構成を収集した。その後の変更は試験、測定用ツール、文書に限られる。
比較対象は [条件待ちで検査した](retry.md#既存負荷への影響) `4ca264c` の各構成。
実行時依存、展開結果、リンクマップ、シンボル、逆アセンブルを照合した。
既存の測定ループ144件は機械語が一致した。生成された `run` とその呼出し先を含む504区間のうち、
488区間はバイト単位で一致した。残り16区間の差は `call` 56か所と `lea` 13か所の相対位置で、
呼出し先のシンボルと `lea` の実効アドレスは一致した。参照先にはソース行番号の変更があり、
両幅の通常版で `log.rs` の2か所と `two_plsf.rs` の1か所を確認した。
予算の分岐、低予算時の命令検査、再試行、時刻取得位置も確認した。

| 構成 | 実行ループ数 | 検査した ELF の SHA-256 |
|---|---:|---|
| 通常32 | 38 | `973e1504a96311272b07ffecbc60b8ae7c4719c4f20b2c945a90e8aa6beb3ea8` |
| 診断32 | 15 | `480d160ecfabe97b3377baca225c7104fb0f005e8fa61afbd78836b251aeac3a` |
| 通常、両幅 | 66 | `e9e2829635e9e87ce25a072aa4eb1738653ac921a9c35d2ca3239d9c4b827519` |
| 診断、両幅 | 25 | `37c273ad5acf455e771cb751b6ad66860e16b34d6e6681acc037f4cdd7f8ded4` |

[32ビット版の短縮試験](../../bench/README.md#承認したバイナリでの短縮試験)で処理率は標準120行、7方式280行、
拡張96行。遅延と診断はそれぞれ標準120行と拡張96行。
[両幅を含む実行ファイル](../user/advanced/version_width.md#同じ実行ファイルでの短縮試験)では版数幅ごとに処理率496行、
診断216行。合わせて17設定2,352行すべてで `verify` と `summarize` が成功し、除外は0組。
各設定の G05 判定と ELF のハッシュを照合した。版幅間の入力は一致し、幅に依存しない Global Lock を除く比較は528対だった。

## 機能別レビューで補強した点

実装担当とは別に正しさ・安全性と性能・計算量の2視点でレビューした。以下は修正後の位置を示す。

| 重要度 | 発生条件と影響 | 対応 |
|---|---|---|
| 中 | 登録直後に更新するだけでは再確認中の通知取りこぼしを検出できない | [待機試験](../../crates/stm-conformance/tests/or_else_wait.rs#L450)で2回目の中止処理中にも左右を個別に更新 |
| 中 | 失敗した操作後の復元・選択・確定や、中止完了前の登録を検査器が許すと不正履歴を見逃す | [履歴検査器](../../crates/stm-conformance/tests/retry_history/oracle.rs#L19)で順序を検査。[対照試験](../../crates/stm-conformance/tests/retry_history/oracle.rs#L335)で中止処理中のアトミック操作は許す |
| 中 | 区画回収の試験も同じ履歴検査器を使うため、再生モジュールを読み込まない構成がビルドできない | [区画回収試験](../../crates/stm-conformance/tests/trim_history.rs#L15)に逐次再生を接続し、分岐の記録部分を独立させた |
| 中 | スタックを取引単位でまとめると成功・未成立の差が隠れる | [集計処理](../../verification/or-else/summarize.py#L109)に入口件数・経路別の範囲を追加 |
| 低 | 偽の起床時に試験の制御信号が重複し、その後の検査が不安定になる | [休止側](../../crates/stm-conformance/tests/or_else_wait.rs#L336)で起床条件を再確認し、停止点の信号を1回に限定 |
| 低 | 条件未成立で2回目の走査に進むときだけ発生する予算上限超過や、`match` 内の退避配列の取り違え | [上限検査](../../crates/stm-ir/tests/shared_verify.rs#L363)と[複合型の実行試験](../../crates/stm-conformance/tests/or_else/typed.rs#L143)を追加 |
