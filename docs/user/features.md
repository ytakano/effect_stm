# Cargo の機能を選ぶ

[最小構成](getting-started.md)の `Cargo.toml` で `effect-stm` の依存設定を変更する。
既定の機能は `ss-pair-ro`、`version64`、`version-groups` である。
`features = ["std"]` のように追加すれば既定の機能も残る。

| 必要な機能 | 指定 | コード側の設定 |
|---|---|---|
| 固定容量の SS-STM | 既定 | `new()?`、`db.worker()` |
| [区画追加](growth.md) | `alloc` | コンテナに `#[growable]` |
| [ログ拡張](advanced/ss_growing_logs.md) | 既定に `alloc` を追加 | `builder().log_growth::<R, W>(limits)` |
| [ホストの条件待ち](retry.md) | `std` | `builder().waiters(n).build()`、`worker.wait()` または `worker.wait_async()` |
| [ホストの要求委譲](async_delegation.md) | `std` | `builder().delegation(n).build()` |
| [no_std の要求委譲](no_std.md) | `delegation` | 同期版の待機関数や非同期版の返信ポートを用意する |
| [明示レイアウト](advanced/typed_layout.md) | `explicit-layout` | 必要な Pool の空き管理方式も選ぶ |

`std` は `delegation` を、`delegation` は `alloc` を含む。
機能を有効にしても、直接実行のストアに委譲ランタイムは作られない。
区画の自動拡張や委譲を使う場合は `db.worker()?` でワーカー作成の失敗も扱う。

## 既定の機能を外す場合

- [TL2](backends.md) だけなら `default-features = false, features = ["tl2", "version64"]` とし、
  `Stm::<Tl2>::new()?` で構築する。`all-backends` は8方式を有効にする。
- セルごとに版を持つ場合は `default-features = false, features = ["ss-pair-ro", "version64"]` とする。
  `ss-pair-ro` は `ss-ordered` と `ss-stm` を含む。[ログ探索の違い](../../crates/effect-stm/README.md#セル別-ss-stm-のログ探索)も参照。
- [版幅](advanced/version_width.md)の指定を省くと通常は64ビットになる。
  他の依存元が `version32` を要求する環境で64ビットの標準型を使うには `version64` を明示する。
  両幅を有効にすると、ストアごとに型で幅を選べる。

Cargo は同じパッケージに対する機能の要求を統合する。想定外の機能が有効なときは、
利用クレートで `cargo +stable tree --locked -e features -i effect-stm` を実行し、依存元を確認する。
