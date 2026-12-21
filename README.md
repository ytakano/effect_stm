# effect_stm
EffectSTM: Software transactional memory for Rust with restricted transaction effects and pluggable backends.

[実装計画](plan/rust_stm_implementation_plan.md) · [DSL拡張](plan/dsl_extensions.md) · [取引例](crates/stm-workloads/src/lib.rs) · [検証と再生](crates/stm-conformance/README.md) · [関連研究](docs/related_work.md) · [作業別の論文索引と解説](docs/papers/README.md)

Global Lock・TL2・NOrec・DCTL・DCOTL・2PLSF・Multiverse を同じ DSL の取引で使えます。
[バックエンドの選び方と実装例](crates/stm-backends/README.md)と
[追加4方式の仕様と制約](plan/rust_stm_implementation_plan.md#55-追加4方式)を参照してください。

[型付き Layout の使い方と旧 API からの移行](docs/typed_layout.md)では、送金、複数語のレコード、Arena、固定長・区画版 Pool を扱います。
取引の引数に `Var<u32>` や `Array<8, Account>` と書き、`Stm::<B>::with_layout` で初期化します。
区画の自動追加は [run_with_growth](crates/stm-host/README.md#空き不足からの拡張と再投入) を呼ぶ場合に限ります。

[トランザクション対応コンテナ](plan/transactional_containers.md)では、固定容量の RingQueue・RingDeque、
自動伸縮する VecDeque、List、B+木の TreeMap・TreeSet と `Var<u32>` を同じ DSL 取引で更新できます。
[キューから取り出して登録する例](crates/stm-conformance/examples/dispatch.rs)と
[通常起動での比較結果](bench/containers/README.md)を用意しています。

[区画を増減できる `SegmentedPool`](crates/stm-host/README.md#区画版の-dsl) も全7方式で使えます。
ホストが取引外で区画を確保し、固定部と公開済み区画を一つの試行で更新します。
空き管理には `FreeList`、`Indexed`、`Bitmap`、`WorkerFreeList`、`HierarchicalBitmap` を選べます。
[空の末尾区画の回収](crates/stm-host/README.md#空の末尾区画の回収)は明示的に1区画ずつ実行します。
通常試行は[区画表のスナップショット](crates/stm-host/README.md#区画表のスナップショット)をロックフリーで取得します。
旧表を参照中でも論理回収でき、実体の解放待ちを示す `Retired` が返ったときは管理側が
`try_reclaim` を呼びます。同じ区画番号を再利用するときも世代を引き継ぎます。

版管理語は既定で32ビットです。64ビット atomic 対応環境では、方式の feature と
`stm-backends/version64` を有効にすると、固定長・区画版のどちらでも
`Tl2` と `Tl2Wide` のようにストアごとに[版幅を選べます](docs/version_width.md)。
両幅とも共有値は32ビット、順序は `SeqCst` です。
[管理領域の決め方](crates/stm-host/README.md#区画の配置と管理領域の決め方)、
[型付きリストの例と履歴の再生](crates/stm-conformance/README.md#区画をまたぐ型付きリスト)、
[方式別のメモリ費用](crates/stm-host/README.md#型付きリストのメモリ費用)、
[版を持つ6方式の排他保守](docs/rebase.md)を参照してください。

Linux の短縮試験では、[既存3方式の120行](bench/smoke.toml)と[全7方式の280行](bench/smoke-seven.toml)を
同じバイナリで検査できます。両設定で異なるのは方式の一覧だけです。
[G05 の判定と両設定の実行手順](bench/README.md)に沿って、標準5負荷の入力、生成された取引、
終了理由、最終状態を確認できます。3方式の本測定計画とは別に扱います。

[4つの研究課題](plan/rust_stm_implementation_plan.md#研究課題と評価方法)のうち、RQ1〜RQ3では生成コードの実行時コスト、
[STAMPアプリケーションでの性能と進捗性](plan/rust_stm_implementation_plan.md#76-stampアプリケーションの評価)、
[Awkernelの実機能への適用可能性](plan/rust_stm_implementation_plan.md#77-awkernelの実機能への適用評価)を扱います。
Linuxでの本測定には[型付き連結リストと二分探索木の性能比較](plan/rust_stm_implementation_plan.md#78-型付きノードの性能比較)と
[既存のRust製STMライブラリとの性能比較](plan/rust_stm_implementation_plan.md#79-既存のrust製stmライブラリとの性能比較)を含めます。
Awkernelの実機評価には[専用のx86マシン](plan/rust_stm_implementation_plan.md#awkernel専用のx86マシン)を用意し、[周期タスクの応答時間と締切超過率](plan/rust_stm_implementation_plan.md#710-リアルタイム性の評価)も測定します。

RQ4では、LinuxとAwkernelでの評価結果をもとに[新しいSTMアルゴリズムを提案・検証します](plan/rust_stm_implementation_plan.md#11-評価結果に基づくstmアルゴリズムの提案と検証)。
DSLの静的解析と実行時の競合情報を組み合わせ、どの条件で性能・進捗性・実時間性を改善できるかを調べます。

Linuxの本測定用PCの準備は[HX90の設定と復帰](bench/hx90.md)を参照してください。

[DSL の値型と入出力](plan/dsl_value_types.md)では、真偽値・32/64ビットの符号付き・符号なし整数・構造体・列挙型を取引の引数や戻り値に使えます。
[予約判定の例](crates/stm-workloads/src/quota.rs)で列挙型の値に応じて処理を分ける `match` を使っています。
[整数の例](crates/stm-workloads/src/integers.rs)では明示変換 `cast::<T>(x)` と演算を試せます。
[名前付きノード参照](plan/node_references.md)では、`next: Ref<Node>` を宣言し、
`read(p[r].next)` で参照を取得できます。
[型付きノード](plan/typed_nodes.md)では、[Arena](crates/stm-workloads/src/readings.rs) と
[世代付き参照を持つ Pool](crates/stm-workloads/src/chains.rs) に構造体を格納し、
全体または1フィールドずつ読み書きできます。
[列挙型のノード](plan/enum_nodes.md)では、Arena・Pool・区画版の値を丸ごと置き換え、
`match` でバリアントごとの値を取得できます。
[リストと二分探索木の例](crates/stm-conformance/README.md#型付きリストと二分探索木)では
`id` だけで探索し、木から両子を持つ根を削除するときは後継の値全体を移します。
[複数ワードの例](crates/stm-conformance/README.md#複数ワードの共有フィールド)では、
`Sample { valid: bool, count: u64 }` を3セルに格納し、同じ取引で真偽値とカウンターを更新します。
