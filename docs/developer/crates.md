# クレートの役割と依存方向

[開発ガイド](README.md) · [ワークスペース定義](../../Cargo.toml)

クレート名から各パッケージの英語 README を開ける。実装の詳細や検証手順は各 README から日本語のガイドを参照する。

## ターゲット

| クレート | 責務と依存の制約 |
|---|---|
| [effect-stm](../../crates/effect-stm/README.md) | 利用者の入口。共通 API と方式、任意のサービスを組み合わせる |
| [stm](../../crates/stm/README.md) | Policy、生成コードの共通処理、待機と委譲の抽象化。具体的な方式に依存しない |
| [stm-spi](../../crates/stm-spi/README.md) | Backend、Attempt、Fault、ログ、診断の契約 |
| [stm-backends](../../crates/stm-backends/README.md) | SPI を実装する方式群。方式ごとに独立した feature を持つ |
| [stm-workloads](../../crates/stm-workloads/README.md) | 共通の取引定義。`stm` の `macros` を明示する |
| [effect-stm-sync](../../crates/effect-stm-sync/README.md) | 管理用の TryMutex。割り込みを禁止せず、スピンもしない |
| [stm-alloc](../../crates/stm-alloc/README.md) | 区画の所有、追加と回収、拡張ログの管理 |
| [stm-delegation](../../crates/stm-delegation/README.md) | ワーカーの登録、要求と返信の受け渡し。`no_std + alloc` でも動く |
| [stm-host](../../crates/stm-host/README.md) | `std` で使う待機ポートと区画 API |

`stm`、`stm-spi`、`stm-backends`、`stm-workloads` は `no_std`、ヒープ不要を維持する。ターゲットの共通処理では `#![forbid(unsafe_code)]` を維持する。任意の機能で必要になるアロケータや64ビット atomic の条件は、その構成で検査する。

## ビルド・検証・計測ホスト

- ビルド時の依存は [stm-macros](../../crates/stm-macros/README.md) → [stm-compiler](../../crates/stm-compiler/README.md) → [stm-ir](../../crates/stm-ir/README.md) の順。構文解析や中間表現をターゲットの実行時依存に加えない。
- [stm-conformance](../../crates/stm-conformance/README.md) が統合試験を持つ。[stm-fixtures](../../crates/stm-conformance/fixtures/README.md) は試験用の構成、[stm-reference](../../crates/stm-reference/README.md) は独立した逐次評価器。後者の利用は `stm-conformance` の開発用依存に限る。
- [stm-bench](../../crates/stm-bench/README.md) が入力、実行、記録、検査、集計を扱い、[stm-bench-clock](../../crates/stm-bench-clock/README.md) が時計を検査する。
- [baremetal](../../ports/baremetal) と [awkernel](../../ports/awkernel) はルートのワークスペースから除外して個別にビルドする。計測と移植の実行時依存は [依存検査](testing.md) で確認する。
