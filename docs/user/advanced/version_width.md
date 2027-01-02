# 版幅の選択と比較

[バックエンドの型](../../../crates/stm-backends/README.md#版幅を型で選ぶ)でストアごとに管理語の幅を固定する。
既定は64ビット。固定長・区画版とも、共有値は1セル32ビット、メモリ順序は `SeqCst`。
[保守](rebase.md)でも同じ幅のまま全利用者を停止する。測定中は保守しない。

## 既存コードの移行

- `SsStm`、`Tl2` などの通常名は64ビット。旧 `SsStmWide`、`Tl2Wide` はそれぞれ同じ型の別名である。
  旧32ビット型のレイアウトや上限が必要なら、`version32` を有効にして
  `effect_stm::backends::{SsStm32, Tl232}` などを使う。TL2 は別途 `tl2` を選択する。
- `effect-stm` で32ビット版だけを使う場合は `default-features = false, features = ["ss-pair-ro", "version32"]`。
  [従来の探索](../../../crates/effect-stm/README.md#セル別-ss-stm-のログ探索)には `ss-stm` を選べる。
  版幅を指定せず方式だけを選ぶ場合は64ビットになる。別の依存が32ビットを要求する構成では、
  通常名を使う側も `version64` を明示すると両幅が有効になる。型名ごとの幅は変わらない。
- 64ビット版は64ビット atomic を必要とする。32ビット版の固定容量ストアでは32ビット atomic で動作する。
  [M55 の独立した起動例](../../../ports/baremetal/boards/README.md)では単一コア・特権実行時に限り、
  既定機能を無効にし `version64,emulated-atomic64` と最終バイナリの割り込み禁止による補完を選べる。
  `alloc`、`delegation`、`std`、`version-groups` はネイティブの64ビット atomic を必要とする。
- 版幅が変わるとストア、作業領域、区画の型やサイズ、`Backend::ID` が変わる。
  DCTL・DCOTL は書き手 ID も同じ幅。Global Lock に版幅はない。
  既存の区画や作業領域を異なる幅のストアに流用しない。

## 既定幅の変更によるメモリ使用量

x86_64 Linux、rustc 1.99.1、release ビルドで両幅を実測した。単位はバイト。
ストアは共有し、作業領域はワーカーごとに確保する。

| 対象 | 32ビット | 64ビット |
|---|---:|---:|
| SS-STM と TL2 の各ストア（1,024セル） | 8,196 | 16,392 |
| SS-STM の `Scratch<16,16>` | 656 | 912 |
| TL2 の送金用 `Context<16,8>` | 400 | 592 |

[SS-STM の計測例](../../../bench/ss-stm/README.md)では、`small` のスタック使用量は両幅とも
直接実行で424バイト、`worker_run` で968バイトだった。これは特定の実行経路の観測値であり、
大容量のログを初期化する場合も含めた上限は別途確認する。
[TL2 の型サイズ](../../../bench/evaluation/resources/README.md)は `layout.csv` で確認できる。

版幅は型で決まり、1試行中のログ走査、再検証、CAS の回数は幅選択によって増えない。
セル数 N、ログ容量 R・W、ワーカー数 P に対し、固定長ストアは O(N)、作業領域の合計は
O(P(R+W+1)) のままである。1試行の処理量の上限を T、試行上限を A とすれば、1要求は O(AT) となる。

## 同じ実行ファイルでの短縮試験

[通常の収集・判定手順](../../../bench/README.md#証跡の収集と判定)に従い、両ビルドで別々に証跡を確認する。
`--version32` 付きでは通常版が標準13型と拡張各5型の処理率・遅延の計66経路、
診断版が標準と拡張各5型の計25経路になる。Global Lock は両幅共通である。

```sh
set -eu
root="results/vw-$(date +%Y%m%d-%H%M%S)-$$"
mkdir -p "$root"
python3 -B bench/g05.py collect "$root/normal" --version32
python3 -B bench/g05.py collect "$root/diagnostic" --diagnostic --version32
```

各ディレクトリにレビュー結果と対象 ELF の SHA-256 を記した `review.md` を作り、確認後に実行する。

```sh
python3 -B bench/g05.py approve "$root/normal" "$root/normal/review.md" --version32
python3 -B bench/g05.py approve "$root/diagnostic" "$root/diagnostic/review.md" --diagnostic --version32
for mode in throughput diagnostic
do
  bin=target/version32/release/stm-bench
  if [ "$mode" = diagnostic ]; then bin=target/version32-diagnostic/release/stm-bench; fi
  for suite in smoke smoke-seven smoke-extended
  do
    if [ "$mode" = diagnostic ] && [ "$suite" = smoke-seven ]; then continue; fi
    prefix="$root/$mode-$suite"
    for suffix in -32 -64
    do
      out="$prefix$suffix"
      sed "s/\"throughput\"/\"$mode\"/" "bench/$suite$suffix.toml" > "$out.toml"
      "$bin" run --config "$out.toml" --out "$out"
      "$bin" verify "$out"
      "$bin" summarize "$out"
      wc -l "$out/runs.jsonl"
    done
    diff -r "$prefix-32/inputs" "$prefix-64/inputs"
    python3 -B bench/version_width.py "$bin" "$prefix-32" "$prefix-64" > "$prefix.csv"
  done
done
```

両幅とも通常版が120・280・96行、診断版が120・96行で、全組の検査と集計に成功することを確認する。
DCTL・DCOTL のある設定では `writer_id_bits` も版幅に合わせる。
この2方式の比較には版と ID の両方の変更が含まれる。[ID 単独の比較](../../../bench/exhaustion/README.md)では版幅を64に固定する。
形式8では両側で各型の実幅を検査し、`version_bits`・`writer_id_bits` 以外の設定、配置（周波数標本を除く）、ビルドと G05 の記録をそろえる。
比較スクリプトは両方を再検査し、全予定行が各出力先にそろう場合だけ比較する。親から行を継承した部分再測定は拒否する。
同じ方式、負荷、モード、ワーカー数、試行上限、seed と実行順で、入力とプログラムを照合する。
Global Lock を除き順に80・240・64・80・64対となる。CSV の時間比は64ビット側の経過時間を32ビット側で割る。
競合で成功件数が変わるため、両方の確定数も併記する。再検査を除く比較は n 行に対し時間 O(n log n)、領域 O(n)。

## VW3 の資源記録

以下は DCTL・DCOTL の両幅で ID が32ビットだった時点の結果である。
現在の `version_cost` は CSV に `writer_id_bits` を併記する。対象外は空欄。

x86_64-unknown-linux-gnu、rustc 1.99.1、LLVM 23.1.1、標準 release。各欄は32 / 64ビット版の順、単位はバイト。
次の例は通常型を計測し、CSV に N=64、256、1024 と Scratch の3構成を出力する。

```sh
cargo +stable run --locked --release -p stm-conformance --features version32 --example version_cost
```

| 方式 | Store<1024> | Store 整列 | 区画内の1セル | セル整列 | Scratch<16,8> | Scratch<17,8> | Tx<1024,16,8> |
|---|---:|---:|---:|---:|---:|---:|---:|
| TL2 | 8196 / 16392 | 4 / 8 | 8 / 16 | 4 / 8 | 400 / 592 | 416 / 616 | 32 / 32 |
| NOrec | 4100 / 4104 | 4 / 8 | 4 / 4 | 4 / 4 | 400 / 400 | 416 / 416 | 24 / 24 |
| DCTL・DCOTL | 12292 / 24584 | 4 / 8 | 12 / 24 | 4 / 8 | 600 / 792 | 624 / 824 | 32 / 32 |
| 2PLSF | 12424 / 12560 | 4 / 8 | 12 / 12 | 4 / 4 | 400 / 400 | 416 / 416 | 32 / 40 |
| Multiverse | 32804 / 65608 | 4 / 8 | 32 / 64 | 4 / 8 | 536 / 600 | 552 / 616 | 32 / 40 |

Scratch と Tx の整列はすべて8。1区画 M セルの配列にはパディング込みのセルサイズを M 倍して使う。
例えば DCTL の64ビット型では M=64 で1536バイト。表・世代履歴・予約分は[所有者の予算](../../../crates/stm-host/README.md#型付きリストのメモリ費用)に別途含める。
`geometry.scratch` は1個分。通常版はワーカーごとに1個、診断版はカウンタ付きのものを
bank で3個、ring と list8 で2個、bit-flip と array-sum8 で1個ずつ保持する。

### コードとスタック

通常版 ELF の `symbols.txt` で `bank::increment::Call` の `run::<16, 8>` のサイズを読み、
`disassembly.txt` の入口で push の個数×8と rsp からの減算量を合計した。呼出先と戻り番地を除く。
標準負荷の `execute::<…, false>` は全13型で1077バイト、入口のスタックは232バイト。
診断版の同じ入口は全5型で1934バイト、520バイトだった。

| 方式 | 通常 run | 通常スタック | 診断 run | 診断スタック |
|---|---:|---:|---:|---:|
| TL2 | 5198 / 3109 | 168 / 184 | 3378 / 3590 | 600 / 600 |
| NOrec | 2924 / 4100 | 168 / 152 | 3837 / 3895 | 552 / 568 |
| DCTL・DCOTL | 3617 / 3578 | 184 / 168 | 対象外 | 対象外 |
| 2PLSF | 2616 / 4096 | 184 / 200 | 対象外 | 対象外 |
| Multiverse | 4828 / 4940 | 184 / 216 | 対象外 | 対象外 |

インライン化でコードの分担が変わる。表は個別関数の静的な測定で、ワーカー全体のスタック最大使用量は未測定。
通常版の66経路と診断版の25経路で、型選択は要求ループに入る前に終わる。
ターゲット側に幅の分岐、ヒープ割り当て、ログ配列の追加コピーはない。

### 時間と上限

通常の短縮試験のうち7方式、private-inc、1ワーカー、上限1、seed 11、1,000要求の経過時間と、
別途 `version_cost` で測った単独書込みの保持時間を示す。単位は ns。
保持時間は固定長ストアの1セルへの読取りを伴わない更新で、開始後の最初の成功 CAS の直後から
最後の解放 store の直後まで。100回の予熱後に1,001回測り、各区間の両端で時計を読む。

| 方式 | 1,000要求の経過時間 | 保持時間の中央値 | 保持時間の95百分位 |
|---|---:|---:|---:|
| TL2 | 44140 / 167761 | 1885 / 1885 | 1956 / 1956 |
| NOrec | 72077 / 35270 | 1885 / 1886 | 1956 / 1956 |
| DCTL | 108395 / 49238 | 1885 / 1886 | 1956 / 1956 |
| DCOTL | 141850 / 48261 | 1886 / 1885 | 1956 / 1956 |
| 2PLSF | 51823 / 56503 | 1886 / 1885 | 1956 / 1956 |
| Multiverse | 51334 / 42883 | 1886 / 1886 | 1956 / 1956 |

他の検査が同時に動く開発環境での短縮試験である。保持時間にはテストフックと時計自体の費用を含み、
この環境で方式間・版幅間の速度差を判定できない。診断版の `lock_hold_ns` は従来通り Global Lock 専用。
通常の処理率測定では要求内にこれらの時計読取りを入れない。

両幅の理論上限は同じ。1試行の共通探索は読取り r 回、書込み w 回で O(r(R+W)+wW)。
固定長の CAS 回数は TL2 が W+1、NOrec が2、DCTL 系が W+2、2PLSF が6+5W、Multiverse が9以下。
[方式別の検証・ロック範囲](../../../crates/stm-backends/README.md)と区画表の借用・解放の回数も維持する。
1試行の上限を T とすると最大 A 試行の1要求は O(AT)、固定長の共有領域は O(N)、
P ワーカーの作業領域は O(P(R+W+1))。保守時の走査と停止待ちは[別に数える](rebase.md#対応と費用)。
