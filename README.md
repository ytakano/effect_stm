# effect_stm
EffectSTM: Software transactional memory for Rust with restricted transaction effects and pluggable backends.

[実装計画](plan/rust_stm_implementation_plan.md) · [DSL拡張](plan/dsl_extensions.md) · [取引例](crates/stm-workloads/src/lib.rs) · [検証と再生](crates/stm-conformance/README.md) · [関連研究](docs/related_work.md) · [作業別の論文索引と解説](docs/papers/README.md)

Linuxでの計測は[短縮試験とG05](bench/README.md)、本測定用PCの準備は[HX90の設定と復帰](bench/hx90.md)を参照してください。

[DSL の値型と入出力](plan/dsl_value_types.md)では、真偽値・32/64ビットの符号付き・符号なし整数・構造体・列挙型を取引の引数や戻り値に使えます。
[予約判定の例](crates/stm-workloads/src/quota.rs)で列挙型の値に応じて処理を分ける `match` を使っています。
[整数の例](crates/stm-workloads/src/integers.rs)では明示変換 `cast::<T>(x)` と演算を試せます。
[型付きノード](plan/typed_nodes.md)では、[Arena](crates/stm-workloads/src/readings.rs) と
[世代付き参照を持つ Pool](crates/stm-workloads/src/chains.rs) に構造体を格納し、
全体または1フィールドずつ読み書きできます。
[リストと二分探索木の例](crates/stm-conformance/README.md#型付きリストと二分探索木)では
`id` だけで探索し、木から両子を持つ根を削除するときは後継の値全体を移します。
[複数ワードの例](crates/stm-conformance/README.md#複数ワードの共有フィールド)では、
`Sample { valid: bool, count: u64 }` を3セルに格納し、同じ取引で真偽値とカウンターを更新します。
