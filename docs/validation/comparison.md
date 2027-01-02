# 比較規則 C1〜C5 の検証記録

[仕様](../../plan/archive/dsl_comparison.md)と[優先順位の変更例](../../crates/stm-workloads/src/priority.rs)に対応する。
基準は S1〜S4 をマージした `e938a4e`。Stable Rust 1.99.1、x86_64 Linux で検査した。

## 仕様と試験の対応

- C1 の[比較能力の検査](../../crates/stm-ir/tests/comparison.rs)は、型定義の妥当性を確認してから、
  構造体と全バリアントを対象にする。参照と参照を含む値は比較できない。
  参照の同一性判定と値の比較は別の操作である。
- C2 の[両 DSL の検査](../../crates/stm-compiler/tests/comparison.rs)では、同型の6演算、式とキー宣言の診断、
  左右の評価順、ハッシュと予算を検査する。両 TIR で手製の不正な演算やキーを拒否する。
  通常 TIR の旧 Equal・Less を検証時に Compare に正規化し、対応する Eq・Lt の従来の符号化を保つ。
- C3 では[Codec の境界](../../crates/stm/src/containers/codec.rs)を緩め、[木の試験](../../crates/stm/src/containers/tree.rs)
  で順序のない値を保持する。[入れ子の比較](../../crates/stm-conformance/tests/differential/comparison_dsl.rs)では
  列挙型と構造体を含む7語の要素を2件読み、両辺の添字を作る関数が同じセルに順番を記録する。
  成功時の印は12、失敗時は0。正常経路は最初に差があっても末尾まで同じでも44命令で、
  読取ログ15件、書込ログ1件を使う。同じセルに印を2回書くので、書込呼出回数とログ件数は異なる。
  読取枠14での ReadFull、予算0〜45、各 SPI 境界での競合と試行上限1・2を模擬 SPI で照合した。
- C4 の[順序の試験](../../crates/stm-conformance/tests/comparisons/order.rs)では、仕様順に並べた異なる値の
  全ペアで6演算を実行し、各ペアと全三つ組で反射律、反対称律、推移律、全域性、等値との一致を検査する。
  8整数型、真偽値、構造体、列挙型では通常・共有の生成 Rust と参照実行を照合する。
  [辞書と文字列](../../crates/stm-conformance/tests/comparisons/words.rs)は登録順、異なる辞書の拒否、
  埋込み NUL、共通接頭部、正規化の異なる文字列、List の等値検索を含む。
  [Map と Set](../../crates/stm-conformance/tests/comparisons/trees.rs)では
  符号付き64ビット、構造体、列挙型のキーを順不同で16件挿入し、容量4のページを分割させる。
  独立モデルは生成型の Ord を使わず、手で割り当てた順位をキーにする。
  満杯時の上書き・重複・新規挿入、検索、全位置、半開区間、空・逆順、削除と回収順を照合した。
- C5 では全7方式で優先順位を変更し、降格・移動先の重複・予算不足の後に同じ作業領域で再実行した。
  [既存取引](../../crates/stm-conformance/tests/legacy.rs)の固定値と差分試験で、
  ハッシュ、予算、物理ログ上限、失敗理由を検査する。
  [標準 API](../user/shared.md#比較と木のキー) と[明示レイアウト](../user/advanced/typed_layout.md#値の比較)に、
  比較表、宣言順変更時の移行、汎用コードの境界を記載した。

基準コミットと今回の `stm-workloads` を `cargo +stable expand --locked -p stm-workloads` で展開し、
モジュールのパスごとに `PROGRAM_HASH`、`K`、`READ_BOUND`、`WRITE_BOUND`、
定義がある場合は `TEMP_WORDS` を照合した。標準構成102件と、`--all-features` で明示レイアウトを含めた
326モジュールの533件で差はなかった。後者には管理方式ごとの特殊化と標準構成の取引が含まれる。
追加は優先順位の例の `submit`、`promote`、`take` の3件である。

## 資源と計算量

比較する値の最大幅を D 語、1試行の比較回数を Q、試行上限を A とする。
固定幅スカラーは1回 O(1)、複合値の比較は最悪で1試行 O(QD)、1要求 O(AQD) である。
[木の下降](../../crates/stm/src/containers/tree.rs)では高さ H、ページ容量 B の各ページ内を二分探索する。
空でない木の検索は内部ページで候補ごとに最大2比較、葉で最大1比較と最後の等値検査を行う。
比較回数は最大 (2H−1)⌈log₂(B+1)⌉+1、比較時間は O(HD log B)。
範囲検索では両端の比較と、走査上限 L に対して最大 L+1 件の終了判定が加わる。
リスト検索は最大 min(長さ, L) 件。項目の移動やログの走査費用は別途必要になる。

比較自体に共有アクセスはない。N セルの共有値は 4N バイト、P ワーカーで読書きログは O(P(R+W))。
共有メタデータは方式依存で、同じアクセス列での再検証、CAS、ログ上限は維持する。
比較の一時値はワーカーごとに O(D) で、ターゲットのヒープ確保はない。
型が許す比較の判定時間は、展開後の全バリアントと全フィールドの個数に比例する。
ビルド時と参照実行で判定し、参照側の範囲検索では両端で1回の判定結果を共有する。
ホストの参照モデルは全順序キーの作成時にフィールドや文字列を O(D) でコピーする。
従来からあるモデル全体の複製や挿入位置の計算も別に必要になる。

[計測例](../../crates/stm-conformance/examples/comparison_resources.rs)は、64ビット整数1個と、
8個の64ビット整数を持ち先頭7個が等しい構造体の比較で、同じ真偽値のセルを更新する。
release で両方とも K=6、R=W=1、報告値56バイト。ストアと作業領域のサイズは各方式内で同じだった。
引数1個は8 / 64バイト、Call は24 / 136バイト、一時語は71 / 99語。
下表は [GDB](../../bench/comparison_watermark.gdb) で測った戻り番地より下の書込みの最深部で、単位はバイト。
呼出元や書き込まれない予約領域を含まず、最悪値の保証ではない。

| 方式 | 成功・再利用 u64 / 構造体 | 予算5で中止 u64 / 構造体 |
|---|---:|---:|
| Global Lock | 312 / 600 | 472 / 776 |
| TL2 | 344 / 648 | 488 / 792 |
| DCTL・DCOTL | 312 / 616 | 488 / 776 |
| 2PLSF | 360 / 648 | 536 / 840 |
| Multiverse | 360 / 664 | 488 / 792 |
| NOrec | 280 / 568 | 440 / 744 |

Global Lock の逆アセンブルでは構造体の引数をスタックへ複数回転送する。
静的経路で引数同士の比較がロック取得前に移動した。
共有値に依存する比較では保持時間が延び得るが、ここでは保持時間を計測していない。

## 再現

```sh
cargo +stable test --locked -p stm-conformance --test comparisons --test differential --test legacy
cargo +stable test --locked --release -p stm-conformance --test comparisons --test differential
cargo +stable test --locked -p stm-conformance --features version64 --test comparisons
repo="$PWD"
out=$(mktemp -d)
cargo +stable run --locked --release -p stm-conformance --example comparison_resources > "$out/comparison-layout.csv"
(cd "$out" && gdb -nx --batch -q -x "$repo/bench/comparison_watermark.gdb" "$repo/target/release/examples/comparison_resources")
objdump -Cd --no-show-raw-insn target/release/examples/comparison_resources > "$out/comparison-asm.txt"
```

両ベアメタルターゲットで優先順位の例を全7方式に展開した一時的な静的ライブラリを release で作成し、
検査対象関数を残してリンクした。未解決シンボル、ヒープアロケータの参照はなかった。
木の固定長プールからノードを確保する処理は含む。ベアメタルでの比較例の実行と
長時間の並行履歴の網羅探索は実施していない。

書式、全機能の Clippy と Rustdoc、ワークスペース試験1,017件、ガイド等の実行例12件が成功した。
両版幅で debug・release の差分107件と比較16件を検査し、長時間探索を除く opacity は
通常89件、版幅64で90件が成功した。独立した両ポートは Global Lock、TL2、NOrec で
ホスト試験と両ターゲットのビルド検査を通した。
