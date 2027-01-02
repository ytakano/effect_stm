# 浮動小数点の検証記録（F1〜F6）

[Issue #29 の受入条件](../../plan/archive/dsl_floating_point.md#5-実装順と受入条件)に沿って、
[共有状態](../user/shared.md#浮動小数点)と[明示レイアウト](../user/advanced/typed_layout.md#浮動小数点を格納する)を検査した。
基準は比較をマージした `0f54c20`。再生コマンドは[検証クレート](../../crates/stm-conformance/README.md#浮動小数点と2語の観測)にまとめた。

## 型、演算、比較（F1〜F3）

- [構文・生成](../../crates/stm-compiler/tests/floating_point.rs)と[手製 TIR](../../crates/stm-ir/tests/floating.rs)で、
  型の混用、整数への暗黙変換、剰余・シフト、浮動小数点を含む木キー、参照を含む複合値の比較を拒否した。
  `0x1f32` は整数として扱う。通常・コンテナ両方で負号は独立した操作となる。
  宣言と逆の順序の `match`、補助関数、反復、複数の取引がある場合も演算型と命令上限を照合した。
- [期待ビット列](../../crates/stm-conformance/tests/floating_point/vectors.rs)は整数で作った。
  生成 Rust とそれぞれの参照実行に、コピー、単項負号、四則など各幅135件を入力した。
  比較は各幅18値の全組合せ（左右を区別）、計648対で6演算を照合した。±0、±∞、非正規化数、正規化境界、
  最大有限値、丸めの中点と両隣、quiet NaN と signaling NaN を含む。
  [10進定数9組](../../crates/stm-conformance/tests/floating_point/literal_cases.rs)には、
  直接 `f32` に丸めると `0x3f80_0001`、`f64` を経由すると `0x3f80_0000` となる値を含めた。
- 四則の NaN は演算ごとに正の quiet NaN にそろえる。単項負号は符号だけを変える。
  [構造体と列挙型](../../crates/stm-conformance/tests/floating_point/aggregates.rs)では
  有効な成分だけで比較した。同じ NaN ビット列の値も等値にならず、±0 は等値になる。
  浮動小数点を含む比較可能な複合型は等値と不等値だけを許す。
- 取引の型、演算、配置、定数ビット列を `program_hash` に含める。
  同じ型と配置で同じ値を読み出す取引のハッシュは、ストアの既定値だけを +0 から −0 に変えても同一となる。
  [初期画像の試験](../../crates/stm-conformance/tests/floating_point/literals.rs)で既定値と
  `with_initial` の上書きを検査した。再生時は初期画像と引数もビット単位で保存する。

## 物理配置、課金、失敗（F4）

`f32` は1語、`f64` は下位から2語の `AtomicU32` に格納する。
値とメタデータは `SeqCst` を維持する。各語で自己書込みを優先し、全語の読取後に値を復元する。
単独のスカラーは1命令で復元し、符号化は1語につき1命令、読書きは各語で1命令を使う。
算術と比較はそれぞれ1命令である。

[計測値の更新](../../crates/stm-workloads/src/calibration.rs)では `previous` に2語、
`samples` に3語ずつ2件、合計8語を使う。固定領域の例では同じ要素を複数回更新する。
R・W は静的な上限で、右端は成功した試行で必要だった読取・書込ログの件数を示す。

| 取引 | K | R | W | 一時語またはレジスタ | 読取 / 書込 |
|---|---:|---:|---:|---:|---:|
| `record` | 22 | 5 | 5 | 80語 | 2 / 5 |
| `correct` | 21 | 6 | 3 | 89語 | 3 / 3 |
| [`fixed_fp::update`](../../crates/stm-conformance/tests/differential/float_fixed_dsl.rs) | 34 | 7 | 5 | 27レジスタ | 2 / 3 |

- [共有状態](../../crates/stm-conformance/tests/differential/float_shared.rs)では参照モデルの論理操作を
  独立した8語の配置に展開した。予算0〜K+1で、通常と命令ごとに課金する経路の双方について
  SPI の操作列、試行数、競合数、終了理由、返却値、全語を照合した。
  [固定領域](../../crates/stm-conformance/tests/differential/float_fixed.rs)では
  浮動小数点の仮書込みに続く整数のオーバーフローで `Arithmetic` と全語の復元を確認した。
- [Arena・固定長 Pool](../../crates/stm-conformance/tests/differential/float_nodes.rs) と
  [区画版 Pool](../../crates/stm-conformance/tests/differential/float_nodes_segmented.rs)で、
  語順、参照の所属と世代、再確保時の +0、列挙型の余白、区画間のコピーと回収を調べた。
  [列と Map](../../crates/stm-conformance/tests/floating_point/collections.rs)は
  NaN のペイロード、負のゼロ、置換前の値、列の等値検索を含む。

## 中止試行の途中観測（F5）

[実スレッドの試験](../../crates/stm-conformance/tests/float_races.rs)では
`0x3ff0_0000_0000_0001` と `0x4000_0000_0000_0002` を各方式で128回交互に書いた。
読者は復元した `f64` を別の2語にコピーする。中止も含め各試行の全イベントが
どちらか一方の値の操作列の接頭辞であることを検査した。明示的な中止後にもコピーは残らない。

同じ試験で `record` の開始、各語の操作後、コミット直前の計12か所に競合を注入した。
上限1では失敗し、上限2では入力ビット列を保って再試行する。2語目の `ReadFull`・`WriteFull`、
予算0〜21、コミット前に注入した `VersionExhausted` は1試行で終了した。
失敗後は全語の不変と同じ `Context` の直後の再利用を確認した。

[停止点を指定する試験](../../crates/stm-conformance/tests/opacity/floating.rs)では
下位語の仮書込み、読取り、コピー、実際の書戻し、競合する書き手のロック取得などで2ワーカーを停止・再開した。
7方式で122通り、`version64` で追加する6方式を含めると230通り。
再試行を分けた計296履歴で中止した試行を含む接頭辞と全セルを検査した。
NOrec の再検証は同一 NaN の書戻しを受け入れ、+0 から −0 への変更を検出した。
Multiverse は同一 NaN でも読取り時の版が変われば競合になる。

## 実行環境

[F6 の再生スクリプト](../../verification/floating-point/verify.py)をリポジトリのルートから実行する。
独立した Cargo ワークスペースを使う。Stable Rust と両ターゲット、Python 3、Clang、LLD、
`llvm-nm`、`llvm-objdump`、`llvm-objcopy`、`llvm-size`、両アーキテクチャの QEMU system が必要である。

```sh
python3 -B verification/floating-point/verify.py
```

検査環境は rustc 1.99.1（LLVM 23.1.1）、Clang・LLD・LLVM ツール 18.1.3、QEMU 8.2.2。
`no_std`、`forbid(unsafe_code)` の [Rust 部分](../../verification/floating-point/src/lib.rs)を
release でビルドし、ターゲットごとの起動コードとリンクした。
通常の実行時依存は `stm`、`stm-spi`、`stm-backends`、`stm-workloads` の4クレート。
両ターゲットの版幅32・64ビットの計4 ELF で、未解決シンボル、ヒープ割当関数、
積和を融合する命令・補助関数は検出されなかった。
逆アセンブリとシンボル表は `verification/floating-point/target/<target>/release/probe.dis` と
同じディレクトリの `probe.nm` に出力する。版幅64ビットの成果物は
`verification/floating-point/target/version64/<target>/release/` に分けた。
[リンカスクリプト](../../verification/floating-point/probe.ld)は Rust の関数ポインタを1個だけ選ぶ。
ツールチェーンの変更でセクション名が変わるとサイズの検査でリンクが失敗する。

| ターゲット | QEMU TCG | text（版幅32 / 64） | data | bss | 演算 |
|---|---|---:|---:|---:|---|
| `x86_64-unknown-none` | pc / qemu64 | 148,213 / 155,173 | 2,040 | 12,288 | ソフトウェア演算 |
| `aarch64-unknown-none` | virt / cortex-a53 | 137,794 / 142,198 | 4 | 0 | FP/SIMD |

単位はバイト。両 DSL の境界試験、7方式、起動処理を含む ELF 全体の `llvm-size` の値である。
x86_64 の bss はページテーブル。別途スタックに256 KiB を用意した。

- [x86_64](../../verification/floating-point/x86_64.S) は Multiboot から長モードへ移り、
  CR0.EM を設定したまま実行する。両幅の加減乗除8関数を含むソフトウェア浮動小数点関連の
  28シンボルについて、シンボルサイズの合計は4,517バイトだった。
- [AArch64](../../verification/floating-point/aarch64.S) は EL1 で FP/SIMD を有効化し、
  FPCR と FPSR を0にした。例外トラップ、非正規化数のゼロ化、既定 NaN モードを無効にし、
  最近接偶数丸めを使う。`fadd`・`fsub`・`fmul`・`fdiv` の単精度・倍精度を確認した。
  実際にタスクを切り替える環境では FP/SIMD レジスタと制御・状態レジスタの保存・復元が要る。
  浮動小数点の例外フラグを取引の入力や出力には使わない。中止時のフラグの復元も保証しない。

全4構成の Global Lock 上で各 DSL の算術等270件、比較648対、リテラル9組が一致した。
`d` を `f32` で 2⁻²³、`f64` で 2⁻⁵² とし、実行時入力による `(1+d)*(1-d)-1` が
両幅で +0 になることも確認した。積和を融合した場合は −d² となる。
FMA に対応する x86_64 Linux ホストでも `RUSTFLAGS='-C target-cpu=native'` を指定した
release で `floating_point` と `float_races` が通った。`floating_point` の逆アセンブリで
単精度と倍精度の加減乗除を確認し、積和の融合命令は0件だった。

## 資源の実測（F6）

`calibration` の各方式について、初期化、4回の `record`、`last_total`、
課金付きの `correct`、回収を1ワーカーで実行した。
非正規化数、−0、signaling NaN、quiet NaN の保存と四則演算後の正規化を検査した。
`Stm` と既定 `Context`（R=6、W=5）は両ターゲットで同サイズ。
各欄は **版幅32 / 64ビット** の順で、Global Lock は両方で同じ型を使う。
メタデータの幅を変更しても共有値は32ビットのセルに格納する。

| 方式 | Stm | Context | x86_64 の最深書換え位置 | AArch64 の最深書換え位置 |
|---|---:|---:|---:|---:|
| Global Lock | 36 / 36 | 192 / 192 | 1,432 / 1,432 | 1,440 / 1,440 |
| TL2 | 68 / 136 | 192 / 280 | 1,480 / 1,624 | 1,568 / 1,600 |
| DCTL | 100 / 200 | 288 / 376 | 1,624 / 1,816 | 1,584 / 1,760 |
| DCOTL | 100 / 200 | 288 / 376 | 1,624 / 1,816 | 1,584 / 1,760 |
| 2PLSF | 232 / 368 | 192 / 192 | 1,616 / 1,776 | 1,632 / 1,760 |
| Multiverse | 292 / 584 | 280 / 320 | 1,880 / 2,248 | 1,872 / 2,544 |
| NOrec | 36 / 40 | 192 / 192 | 1,416 / 1,416 | 1,440 / 1,440 |

単位はバイト。方式ごとにスタックを `0xa5` で埋め、呼出しから戻って結果を表示する前に走査した。
ストアと作業領域のローカル変数を含む。境界値試験は独立した関数とし、各ワーカーへ直接分岐することを
逆アセンブリで確認した。未書込みの予約領域や同じバイト値を残す書込みは検出できない。
この深さからスタックポインタの最大変位や最悪時のスタック上限は決められない。

[ホストの計測例](../../crates/stm-conformance/examples/float_resources.rs)は
x86_64 Linux の標準版（release）で `correct(1, -1.0, ±0.5)` を交互に実行する。
1ワーカー、試行上限1、予算21、競合なし。1,000回の予熱後の10,000標本で、
最初のロック取得 CAS の成功直後から最後の解放 store の直後までを計った。
2PLSF は最初の読者ビット設定直後から最後の読者ビット解除直後までとし、参加枠の解放を除いた。
初回のワーカー ID 取得を除き、検証回数は別のカウンタ付き実行から取得した。

| 方式 | 成功 CAS | 検証回数 | 中央値 (ns) | 99百分位 (ns) |
|---|---:|---:|---:|---:|
| Global Lock | 1 | 対象外 | 1,886 | 2,375 |
| TL2 | 4 | 1 | 1,886 | 2,375 |
| DCTL | 3 | 1 | 1,886 | 2,444 |
| DCOTL | 3 | 1 | 1,886 | 2,444 |
| 2PLSF | 4 | 0 | 1,955 | 2,445 |
| Multiverse | 1 | 3 | 1,886 | 2,444 |
| NOrec | 1 | 0 | 1,886 | 2,374 |

他の検査も走る開発環境での観測であり、テストフックと時計を読む時間も含む。
方式間の速度差や実機のロック保持時間を推定する用途には使えない。

## 計算量の見積もり

- ターゲットでは固定幅の演算は1回 O(1)。ソフトウェア演算の実行時間は入力に依存し得る。
  最大経路長 K、読書きの呼出回数 r・w、ログ容量 R・W に対し、1試行の本体とログ探索は
  O(K + r(R+W) + wW)。同じ幅の整数と物理語数は等しく、`f32` から `f64` に広げると
  単独の共有値の読書きでは各1語増える。複合値の等値判定は有効成分数に比例する。
- [方式別の処理](../../crates/stm-backends/README.md)は変えていない。
  整列と自己ロック照合を行う場合は O((R+W) log(W+2))、NOrec の再検証は O((r+1)R)。
  固定長の1試行の CAS 上限は Global Lock が1、TL2 が W+1、DCTL 系が W+2、NOrec が2、
  2PLSF が 6+5W、Multiverse が9。区画表の登録には別に最大1回かかる。
  Global Lock と2PLSF の読者は保持中に算術を行い得る。他方式の更新ロックはコミット処理で取得する。
  初回を含む試行上限が A なら、1要求は方式別の処理を含めた1試行の上限の最大 A 倍となる。
- N セルの値は4Nバイトで、固定長の共有領域はメタデータ込みで O(N)。
  P ワーカーのログと管理状態は O(P(R+W+1))。区画版は宛先の借用・解放のために
  ワーカーごとに O(W)、2PLSF では O(R+W) のスタック領域を使う。
  [コンテナの変換](../../crates/stm/src/containers/mod.rs)は従来の64語の固定配列を使う。
  初期化・回収中には型付き配列と物理画像が共存し得る。ホストでの `Reading` は16バイト、
  `Initial` と `Values` は各40バイト。通常の試行中に全画像のコピーやヒープ確保は追加していない。
- ビルドホストではコンテナ TIR の検証で演算型も取得する。型幅など既定の制限下で
  展開後の命令数 I（1取引あたり最大256）に対し O(I) の走査を行う。
  モジュール内の取引数 T、単項負号と二項演算の総数 E に対し、生成まで保持する型情報は O(T+E)。
  検証済みの取引と型を組にして引き継ぎ、生成時の再検証を省いた。

## 回帰と検証の範囲

`cargo +stable expand --locked -p stm-workloads` で基準と今回の展開結果を取り出し、
モジュールのパスごとに `PROGRAM_HASH`、`K`、`READ_BOUND`、`WRITE_BOUND`、
定義がある場合は `TEMP_WORDS` を照合した。標準105件と、`--all-features` で
明示レイアウトと特殊化を含む329モジュール536件に変更はなかった。
新規は `calibration` の4取引。小幅整数の実装前の標準100件、特殊化込み531件も維持した。

Stable Rust の fmt、全ターゲット・全機能の Clippy、ワークスペース試験1,060件が通った。
標準版と `version64` の debug・release で差分試験117件と値型拡張の試験42件を照合した。
`version64` の回帰試験332件にはこの159件を含む。`model` の履歴検査は
`--skip exhaustive_` を指定し、標準版90件、`version64` で91件が通った。
両ターゲットで標準・明示レイアウト、各方式単独のビルドと依存グラフを確認した。
独立した `ports/baremetal` と `ports/awkernel` は各3方式でホスト試験と両ターゲットのビルド検査を行った。

QEMU では割込みとタスク切替のない単一 CPU で両版幅を実行した。
長時間の網羅探索、実機の浮動小数点状態の切替、HX90 本測定は今回の検証に含まない。
