# 共有ノードの検証記録（#54）

[利用例](../user/containers.md#共有ノードの確保と解放)と[実装仕様](../../plan/archive/shared_node_references.md)に対応する。
対象は固定容量の `Pool<T,L>` と、その宣言を指す共有ルートと参照欄である。

## 正しさと失敗時の状態

| 対象 | 確認した内容 |
|---|---|
| [IR](../../crates/stm-ir/tests/shared_nodes.rs)・[DSL](../../crates/stm-compiler/tests/shared_nodes.rs) | 同型の別領域、補助関数、反復、分岐を扱い、所属違い、参照の偽造・持ち出し、配置や費用の桁あふれを拒否 |
| [実行時の境界](../../crates/stm/src/containers/node_pool/tests.rs) | 最終世代、満杯、入辺数の上下限、同値再代入、アクセス失敗と予算切れの後に状態を検査 |
| [逐次照合](../../crates/stm-conformance/tests/shared_nodes.rs) | 全8方式と SS-STM の基本版の計9構成で、各100 seed × 1,000要求。生成コードと参照実行の結果、管理語を含む全セルを独立した配列モデルと照合 |
| [復元](../../crates/stm-conformance/tests/shared_nodes_recovery.rs) | 右辺での再確保、古い参照、二重解放、条件未成立、明示中止、`or_else` の左右の読取依存、競合する各位置での再試行と作業領域の再利用 |
| [並行履歴](../../crates/stm-conformance/tests/opacity/shared_nodes.rs) | 全8方式で各52通り、計416履歴。追加・除去、解放・再確保を競合させ、中止した試行を含む各有限接頭辞の観測、両要求の結果と最終状態を照合 |
| [公開 API](../../crates/effect-stm/tests/shared_nodes.rs) | 既定構成、`std,global`、既定機能なしの `ss-stm,version32,alloc` で該当する試験を実行。待機、委譲、版共有、拡張可能な別コンテナとの共存を確認 |

配列モデルは要求ごとに全ルートと生存スロットから入辺を数え直す。自己ループ、2ノードの閉路、
到達不能な生存ノードが持つ辺と満杯は固定例でも確認した。DCTL・DCOTL では検査専用の別読者が
直前の書込者の時刻に当たることがある。この全セル検査だけは読取競合後に1回再開できる。
検査対象の逐次要求は試行上限1のままである。

確保して空参照か調べる取引では `K = 11`、読取3、書込5。予算0〜11の各点で
`Observer` が予測するアクセス列と実際のセル番号・値、終了理由が一致した。
既存の shared と明示レイアウトの逐次・差分試験も実行した。
長時間の網羅探索と実機上の実行は含めていない。

## 解放の操作数

[計数試験](../../crates/stm-conformance/tests/shared_nodes/costs.rs)は全参照欄を同じ対象に向け、
ルート読取りと切断の分を除いて `free` のセルアクセスを数える。
右端はルートの操作を含む取引全体の生成上限で、順に `K, READ_BOUND, WRITE_BOUND, TEMP_WORDS` を示す。

| 容量 L | 参照欄 F | 実測読取 | 実測書込 | 取引全体の上限 |
|---:|---:|---:|---:|---|
| 3 | 1 | 6 | 5 | 30, 13, 8, 68 |
| 1,000 | 1 | 6 | 5 | 30, 13, 8, 68 |
| 3 | 4 | 15 | 11 | 48, 22, 14, 68 |

同じセルの再訪を含む。理論上限の `3 + 3F` 読取、`3 + 2F` 書込と一致し、容量 L の走査はない。
入辺が残れば状態と入辺数の2読取で終了する。セル操作からログ探索を含む1試行と1要求への換算は
[仕様の第6節](../../plan/archive/shared_node_references.md#6-ログ命令メモリの見積もり)に示す。

## 入辺の集中と資源

[測定コード](../../crates/stm-bench/examples/shared_nodes.rs)を Linux x86_64、AMD Ryzen 9 5900HX、
rustc 1.99.1、release、64ビット版 SS-STM で実行した。2ワーカーはそれぞれ専用の始点を持ち、
辺の追加と除去を交互に成功させる。1人50,000要求、1要求は初回を含め最大3試行。
終点を分ける条件と共有する条件の順序をラウンドごとに入れ替えた。確保と最終解放は計時外。
各ラウンドは最初の開始から最後の終了までを計時した。

| 終点 | 成功件数/秒 | 試行数/要求 | 試行上限到達率 | Read 競合 | WriteLock 競合 |
|---|---:|---:|---:|---:|---:|
| 分散 | 8,362,773 | 1.000 | 0% | 0 | 0 |
| 集中 | 4,767,752 | 1.452 | 11.606% | 78,124 | 261,442 |

[生データ](../../bench/containers/shared_nodes.jsonl)の先頭12行を使用。速度と率は各条件6回の中央値、
競合は6回の合計。`reasons` の順は Begin、Read、WriteLock、ClockReservation、Validation で、
表にない理由はすべて0件。最後の2行は別実行の診断版で、分散・集中の順に CAS 試行が
200,000・271,390、検証が1,150,000・1,662,578、ログ走査項目が6,950,000・9,904,396 だった。
CPU 固定なしの短時間測定であり、ロック保持時間は測っていない。他の機種や方式の性能は推定しない。

- 辺の更新取引の生成上限は `K = 35`、読取13、書込3、`TEMP_WORDS = 78`。
  単独で追加・除去すると各6読取枠、2書込枠を使う。1枠ずつ減らして対応する失敗を確認した。
- 17セルの値は68バイト。管理情報を含む共有ストアは280バイト、ワーカーごとの `Context` は
  全取引用968バイト、更新専用424バイトだった。
- [GDB のスタック計測](../../bench/containers/shared_nodes.gdb)では呼出し側のフレームが
  マーカーの戻り番地込みで2,080バイト。その下で書き換えた深さは構築64、初期確保536、
  辺の更新616、全解放648、回収0バイト。公開値がないので回収は最適化で消え得る。
  この実行経路での観測値であり、スタックの安全上限には使えない。

## 再現用の主なコマンド

```sh
cargo +stable test --locked -p effect-stm-ir -p effect-stm-compiler --test shared_nodes
cargo +stable test --locked -p effect-stm-core --lib containers::node_pool
cargo +stable test --locked -p stm-conformance --features version-groups --test shared_nodes --test shared_nodes_recovery
cargo +stable test --locked -p stm-conformance --test opacity shared_nodes::
cargo +stable test --locked -p effect-stm --features std,global --test shared_nodes
cargo +stable test --locked -p stm-conformance --features version-groups --doc
cargo +stable test --locked -p stm-bench --features version-groups --example shared_nodes
cargo +stable build --locked -p stm-bench --features version-groups --release --example shared_nodes
target/release/examples/shared_nodes
gdb -q -nx --batch -x bench/containers/shared_nodes.gdb target/release/examples/shared_nodes
for target in x86_64-unknown-none aarch64-unknown-none; do
    cargo +stable check --locked --target "$target" -p effect-stm -p stm-workloads
    cargo +stable check --locked --target "$target" -p effect-stm --no-default-features --features alloc,tl2
    cargo +stable tree --locked --target "$target" -p effect-stm -p stm-workloads --edges normal,no-proc-macro
done
```
