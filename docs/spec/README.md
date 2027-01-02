# EffectSTM の実装仕様

アプリケーションは [effect-stm](../../crates/effect-stm/guide.md) の `stm_module!` で共有状態と取引を定義する。ビルド時に取引の型と資源上限を検査して Rust を生成し、実行時には一つのストアを共有してワーカーごとの作業領域で試行する。

| 変更する部分 | 維持する契約 |
|---|---|
| [取引の実行](transactions.md) | 入力の束縛、命令予算、試行の数え方、失敗と再投入 |
| [メモリモデル](memory_model.md) | 途中観測の整合性、確定と解放、版の保守 |
| [SPI](spi.md) | ストアと試行の借用、ログ、区画、外部方式の責務 |
| [DSL とコード生成](dsl/README.md) | 値、反復、局所状態、検証と生成コードの対応 |
| [バックエンド](backends/README.md) | 8方式の読取・更新手順、[SS-STM の版共有とログ拡張](backends/ss_stm.md)、[実行制御](backends/execution_control.md) |
| [コンテナとノード](containers/README.md) | 型付き配置、参照の寿命、確保・解放と区画管理 |
| [選択と条件待機](waiting/README.md) | `or_else` の復元、再確認、選択通知、解除 |
| [要求委譲](delegation/README.md) | 参加判定、実行権と試行枠の移転、返信とキャンセル |

## ビルドと実行の境界

[公開 feature](../../crates/effect-stm/Cargo.toml) の既定値は `ss-pair-ro`、`version64`、`version-groups`。固定容量の基本構成は `no_std` でヒープを使わない。共有値には32ビット atomic が必要で、既定の版管理には64ビット atomic も使う。

- `alloc` は区画管理と対象方式のログ拡張を利用可能にする。拡張対象と上限は宣言やビルダーで指定する。
- `delegation` は `alloc` を含む。同期・非同期の要求委譲をポートと組み合わせて使える。
- `std` は上記とホストの待機ポートを含む。待機枠や委譲をビルダーで有効にする。これら3構成は64ビット atomic を前提とする。
- `explicit-layout` は領域ハンドルを渡す低水準の宣言を有効にする。既定の宣言は `pub shared`。両者の構文と生成 API には違いがある。

[effect-stm-core](../../crates/stm/src/lib.rs) は具体的な方式に依存せず、[effect-stm-spi](../../crates/stm-spi/src/lib.rs) が実行時の境界になる。マクロ、コンパイラ、IR はビルドホストで動く。[参照実行](../../crates/stm-reference/guide.md)は検証用であり、計測・移植先の実行経路には入らない。変更時は[適合試験の対象と再生方法](../../crates/stm-conformance/guide.md)から影響する検査を選ぶ。
