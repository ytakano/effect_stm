# バックエンドを追加する

[開発ガイド](README.md) · [既存方式の実装と費用](../../crates/stm-backends/guide.md)

## 実装と登録

1. 逐次化点、競合時の打ち切り、版の枯渇、失敗後に復元する状態を決める。中止する試行が読み取れる値も含めて [不変条件](invariants.md) を説明する。
2. [effect-stm-backends の feature](../../crates/stm-backends/Cargo.toml) に単独で選べる名前を追加し、`all-backends` に含める。[モジュール定義](../../crates/stm-backends/src/lib.rs) と、版幅別の型を持つ場合は [exports](../../crates/stm-backends/src/exports.rs) を更新する。
3. [Backend と Attempt](../../crates/stm-spi/src/lib.rs) を実装する。固有の `ID`、共有 `Store<N>`、ワーカー専用 `Scratch<R, W>`、両方を借りる `Tx` を定義する。[Global Lock](../../crates/stm-backends/src/global.rs) が最小構成を追う入口になる。診断未対応の計数は `None` にする。
4. 区画、排他的保守、分岐復元、待機依存の列挙などは対応する SPI の前提を満たす場合に実装する。最適化用のヒントを無視しても正しく動作する経路を確保する。
5. 利用者に公開する場合は [effect-stm の機能](../../crates/effect-stm/Cargo.toml) と [再公開](../../crates/effect-stm/src/lib.rs) を更新する。比較に加える場合は [入力検査](../../crates/stm-bench/src/input.rs)、[登録・実行](../../crates/stm-bench/src/measure.rs)、記録の検査と集計も確認する。既存の比較条件は維持する。

## 受け入れの確認

- [共通試験の方式一覧](../../crates/stm-conformance/tests/support/backends.rs) に対応範囲を登録する。版幅や固定長・区画の組み合わせを確認し、[履歴試験](../../crates/stm-conformance/tests/opacity.rs) の方式別呼び出しも追加する。
- 部分的にロックを取得した直後、版の予約後、再検証中など方式特有の停止点で失敗させる。取得済み資源の解放、値の保持、次の成功を確認する。保持者を停止したまま競合側が上限内に終了することも試す。
- [検証手順](testing.md) の単独 feature、共通試験、履歴試験、対象ターゲットの検査を選ぶ。実装の説明には共有メモリ、ワーカー別メモリ、1試行の走査と同期の上限、非対応機能を記す。
