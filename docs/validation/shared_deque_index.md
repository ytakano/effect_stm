# 共有 Deque の添字アクセスと部分更新の検証記録

[仕様と受入条件](../../plan/archive/shared_deque_index.md)に沿って、[利用例](../user/containers.md#deque-の一部だけを読み書きする)の
部分更新、失敗時の復元、位置解決の費用を確認した。数値はローカルの短時間測定で、性能の保証には使わない。

## 正しさ

- DI1　[コンパイラ](../../crates/stm-compiler/tests/shared_deque_index.rs)と
  [IR](../../crates/stm-ir/tests/shared_deque_index.rs)で型、射影、添字の定数畳込み、不正な引数、
  最終配置の桁あふれを検査した。添字を使わないモジュールでは配置、予算、ハッシュを維持する。
  [参照実行との照合](../../crates/stm-conformance/tests/shared_deque_index.rs)では固定リングの折返し、
  引数の評価順、同一試行内での変更、静的・動的予算を確認した。
- DI2　[リングの単体試験](../../crates/stm/src/containers/linear/tests/indexed_deque.rs)でリンク・索引・回収順を照合した。
  両端が部分充填の場合、満杯の中間ノードの head が0以外の場合、容量1、世代不一致・枯渇を含む。
  セルアクセスを記録し、管理語の読取りが固定で2回、1件入りノードで6回、複数件入りで最大14回、
  ノード解決が最大2回、データ転送が指定した語に限られることを確認した。
- DI3　[サイト間の結合](../../crates/stm-conformance/tests/shared_deque_index/graph.rs)では
  1ブロックの状態で `connect(255, 256)` が `OutOfBounds` になり、先の書込みも破棄された。
  区画追加と再投入はともに0回。2ブロック目の追加後は同じ入力で両方向とも成功した。
  読書きログ不足、命令予算不足、明示中止、`or_else`、8ブロック目の追加、回収・再追加も検査した。
  [異なる所有者での再利用](../../crates/stm-conformance/tests/shared_deque_index/reuse.rs)では、
  2語の書込みを1群にできる場合と2群に分ける場合を検査した。
- DI4　[並行試験](../../crates/stm-conformance/tests/opacity/segmented/shared.rs)では、
  SS-STM、版共有 SS-STM、TL2 でフィールド更新と全体読取りを交差させ、中止した試行を含む履歴の
  接頭辞を照合した。別の SS-STM 試験では解決済みスロットへの書込み直前に停止させ、
  他ワーカーが先頭の削除と末尾への再割当、または全件削除と区画の退役を行った。
  再開した試行が競合し、古い値の書込み命令が共有メモリに届かないことを記録した。
  保持中の回収は `InProgress` となり、解放後には回収と再公開が成功した。

[公開 API の試験](../../crates/effect-stm/tests/deque_index.rs)は固定、alloc、std、版共有の有無を含む。
委譲の待機・引継ぎ後には移動後の要素が選ばれた。既存の `shared_arrays` と `shared_model` も合格した。
`x86_64-unknown-none` と `aarch64-unknown-none` で既定の固定容量と
`--no-default-features --features alloc,tl2` の拡張を含む添字の例をビルドした。
実機実行と長時間の網羅探索は対象外。

主な再現コマンドを示す。

```sh
cargo +stable test --locked -p effect-stm-ir --test shared_deque_index
cargo +stable test --locked -p effect-stm-compiler --features version-groups --test shared_deque_index
cargo +stable test --locked -p effect-stm-core --lib containers::linear::tests
cargo +stable test --locked -p stm-conformance --features version-groups --test shared_deque_index --test shared_arrays --test shared_model
cargo +stable test --locked -p stm-conformance --features model,version-groups --test opacity explore::segmented::shared:: -- --skip exhaustive_
cargo +stable test --locked -p effect-stm --features std,global --test deque_index
cargo +stable test --locked -p stm-conformance --features version-groups --doc
```

## 4096ブロックの宣言にかかる費用

[計測プログラム](../../crates/stm-bench/examples/deque_index.rs)の `--stack` では `append` と `connect` を宣言した。
`Site` は2語、配列長256、初期見込み4。1ノード1ブロック、1区画7ノード、初期1区画、最大586区画。
固定部4,115セルのうち索引は4,098セルを使う。SS-STM のセル幅16 B では索引だけで65,568 B になる。

| 項目 | x86_64、SS-STM、版幅64ビット |
|---|---:|
| ストアの初期予算 / 最大予算 | 161,772 / 34,183,032 B |
| ストア本体の型サイズ | 66,144 B |
| 共通 Context / `Context<SsStm, 13, 2>` | 47,192 / 392 B |
| `connect` の K / R / W / TEMP_WORDS | 36 / 13 / 2 / 143 |
| 構築 / 2回追加 / 回収の追加スタック深さ | 214,832 / 78,528 / 82,928 B |
| `connect` の追加深さ、共通 / 専用 Context | 76,608 / 816 B |

予算にはストア本体を含む。ワーカーの容量は宣言した取引に依存する。
`connect` は別ブロックなら実際のログが読取り10語、書込み2語で足り、同一サイトなら7語と1語で足りた。
生成上限を使う専用 Context でも同じ結合を検査した。全幅の追加を同じ Context で実行する場合は容量が増える。

[GDB の計測](../../bench/containers/deque_index.gdb)ではスタックを事前に拡げ、各区間の直前にマーカーの
戻り番地より下の1 MiB を塗り、次のマーカーで変更された最深部を求めた。表の追加深さは
`probe` 入口からマーカーまでの固定分215,008 B を除く。構築時なら入口から計429,840 B だった。
準備用の関数や上位の呼出し元、割込みは含まない。最適化と呼出し側にも依存し、上限を証明する値ではない。

## SS-STM の版共有と部分更新

AMD Ryzen 9 5900HX、Linux x86_64、rustc 1.99.1、release、CPU 固定なしで計測した。
性能比較では1サイトを `state: u32`、`peer: u32`、`wide: u64` の4語、1ブロックを17サイトとした。
この構成でも1ノード1ブロックになる。2ブロックを計時前に投入し、各ワーカーが同じ順の入力を
1要求最大8試行で処理する。最初のワーカーの開始から最後の終了までを計時し、最後に全サイトを検算した。
診断カウンターは別実行で取得した。

```sh
cargo +stable build --locked --release -p stm-bench --features growable-groups --example deque_index
target/release/examples/deque_index > /tmp/deque_index.jsonl
gdb -q -nx --batch -x bench/containers/deque_index.gdb target/release/examples/deque_index
```

単独実行、成功1件当たりの値を示す。対になった数値はセル別 / 版共有の順。
R と W は異なるセルの登録数。競合のない実行でセル別の CAS 数が W に、版共有の CAS 数が
書込先の代表数に一致することを使い、転送幅と推論した群数を検算した。

| 操作 | R,W の上限 | R,W の実績 | CAS | 再検証した版数 | 成功件数/秒の中央値 |
|---|---:|---:|---:|---:|---:|
| Set、1語の上書き | 7,1 | 7,1 | 1 / 1 | 28 / 28 | 2,790,774 / 5,003,135 |
| Inc、1語の加算 | 14,1 | 8,1 | 1 / 1 | 83 / 35 | 2,011,791 / 3,420,183 |
| Wide、2語の加算 | 15,2 | 9,2 | 2 / 1 | 97 / 35 | 1,792,395 / 3,088,295 |
| Whole、配列全体を読み書きして1語加算 | 81,68 | 75,68 | 68 / 51 | 3,232 / 1,660 | 69,856 / 119,181 |

2ワーカーでの抜粋。各列は通常実行3回の中央値。Set、Inc、Wide は1人16,384件、Whole、Resize は512件。
Resize は一方が先頭ブロックを加算し、他方が確保済み区画で3ブロック目を末尾に追加・削除する。
伸縮側は全件成功を検査した。成功数には両ワーカーの操作を含む。

| 操作と対象 | 成功件数/秒 | 競合した試行数 | 試行上限に達した要求数 |
|---|---:|---:|---:|
| Set、同じ語 | 2,610,220 / 3,587,175 | 35,124 / 8,871 | 8 / 0 |
| Inc、同じ語 | 781,650 / 1,560,451 | 61,382 / 33,422 | 247 / 60 |
| Inc、同一サイトの別フィールド | 1,475,807 / 2,626,144 | 110 / 1,005 | 0 / 0 |
| Inc、同一ブロックの別サイト | 1,697,666 / 3,124,139 | 108 / 918 | 0 / 0 |
| Inc、別ブロック | 1,805,904 / 3,297,330 | 73 / 919 | 0 / 0 |
| Whole、同一ブロックの別サイト | 11,351 / 21,815 | 2,422 / 2,537 | 285 / 304 |
| Resize | 166,914 / 232,692 | 604 / 402 | 69 / 46 |

[全228件の記録](../../bench/containers/deque_index.jsonl)には条件ごとに試行数、ワーカー別成功数、
上限到達、競合の内訳（開始、読取り、書込ロック、時計予約、検証）を含めた。
`derived_committed` は成功した操作の件数と固定のアクセス先数から算出した合計。
伸縮分は同じ追加・削除列を単独再生し、読取登録数と2方式の CAS 数から求めた。
`diagnostic` は失敗試行を含む実測の合計で、通常実行の処理率と直接組み合わせられない。
別サイトの部分加算で上限到達はなかったが、版共有で競合数が増える条件もあった。

理論上、添字の位置計算は O(1)、転送は対象幅 w に対して O(w)。索引の初期化と追加の共有領域は
各 Deque の最大ノード数 Q に対して O(Q)。ノード追加・解放時は索引を各最大3語読み書きする。
1試行にセル操作 a 回、命令上限 K、線形ログ容量 R、W とすると本体は O(K + a(R+W))。
SS-STM の書込み x 語の整列は O(x log x)。版共有で代表 g 個なら取得前の照合は最悪 O(gR)、
ロック取得は最大 g 回の CAS で、取得後の再検証と x 語の公開も必要になる。
添字更新だけでは索引自体に書込ロックを取らない。H ワーカーのログは O(H(R+W))。
再投入なしなら1要求は最大 A 試行で、[再投入を含む上限](../../plan/archive/shared_deque_index.md#5-資源の見積もり)は別に扱う。
