# EffectSTM の開発ガイド

[総合索引](../README.md) · [現行仕様](../spec/README.md)

変更対象の仕様と、下表の作業に対応する実装を一緒に読む。作業を始める前に、変える挙動、維持する契約、影響する利用側と検査を決める。エージェントの作業分担とレビュー手順は [AGENTS.md](../../AGENTS.md) に従う。

| 作業 | 最初に読む文書 | 確認すること |
|---|---|---|
| 取引の実行を追う | [アーキテクチャ](architecture.md) | コンパイル時と実行時の境界、要求と試行 |
| 依存関係や feature を変える | [クレートの役割](crates.md) | 実行環境、依存の向き、ヒープの要否 |
| 利用者向けの型やメソッドを変える | [API の境界](api_boundaries.md) | 再公開、生成 API、利用側での互換性 |
| ログ・コミット・再試行を変える | [不変条件](invariants.md) | 中止した試行の観測、公開前の検査、資源の解放 |
| 方式を追加する | [バックエンドの追加](adding_backend.md) | SPI、単独ビルド、共通試験への登録 |
| 構文・型・命令を追加する | [DSL の拡張](extending_dsl.md) | 拒否例、資源上限、生成結果と参照実行の一致 |
| 変更の検査とマージ判定を行う | [検証手順](testing.md) | 対象の絞り方、検査を広げる条件 |
| 仕様や例を更新する | [文書の保守](documentation.md) | 正本、参照元、リンクと実行例の検査 |

計測条件や結果の検査は [ベンチマークの手引き](../../bench/README.md)、履歴の再生は [並行実行の検査](../../crates/stm-conformance/README.md) を参照する。

## 変更箇所から契約と試験を引く

| 対象 | 仕様 | 実装 | 回帰試験 |
|---|---|---|---|
| 生成コード | [DSL](../spec/dsl/README.md) | [コンパイラ](../../crates/stm-compiler/src) | [参照実行との照合](../../crates/stm-conformance/tests/differential.rs) |
| 取引と再試行 | [共通規則](../spec/transactions.md) | [ランタイム](../../crates/stm/src) | [共通試験](../../crates/stm-conformance/tests/common.rs) |
| ロック・ログ | [SPI](../spec/spi.md)、[整合性](../spec/memory_model.md)、[各方式](../spec/backends/README.md) | [バックエンド](../../crates/stm-backends/src) | [履歴](../../crates/stm-conformance/tests/opacity.rs)、[弱メモリ](../../verification/weak-memory/README.md) |
| 共有状態・区画 | [コンテナ](../spec/containers/README.md) | [生成器](../../crates/stm-compiler/src/containers)、[区画管理](../../crates/stm-alloc/src) | [区画回収](../../crates/stm-conformance/trim_history.md) |
| 待機と通知 | [分岐と再投入](../spec/waiting/README.md) | [待機登録](../../crates/stm/src/wait.rs) | [条件待ち](../../crates/stm-conformance/tests/retry.rs)、[代替分岐](../../crates/stm-conformance/tests/or_else.rs) |
| 要求委譲 | [実行権と返信](../spec/delegation/README.md) | [委譲ランタイム](../../crates/stm-delegation/src) | [非同期委譲](../../crates/stm-conformance/tests/async_delegation.rs) |
