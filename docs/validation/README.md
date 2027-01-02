# 検証記録を探す

[総合索引](../README.md) · [現行仕様](../spec/README.md) · [変更時のテスト選択](../developer/testing.md)

各記録の対象は、検証時のリビジョン、feature、入力、実行環境と探索範囲に限られる。
過去の記録には当時のパッケージ名が残る。現行版で再実行するときは[パッケージ名と依存名](../developer/crates.md#パッケージ名と依存名)を確認する。
機能追加前の結果に含まれる方式数や既定値は現行構成と異なる場合がある。
短縮試験の成功から実機での性能や任意の並行実行の正しさは判断できない。

| 対象 | 検証した性質・再現情報 |
|---|---|
| 共有状態 DSL | [生成 API と資源差](shared.md)、[型付き Layout](typed_layout.md)、[生成コードと手書き Rust](codegen.md) |
| 値と演算 | [小幅整数](small_integers.md)、[比較規則](comparison.md)、[浮動小数点](floating_point.md) |
| 反復と局所状態 | [命令上限とスロットの再利用](long_transactions.md)、[型付きローカル](shared_local_variables.md)、[探索](shared_search.md) |
| コンテナ | [配列の格納](shared_container_arrays.md)、[Deque の添字](shared_deque_index.md)、[ノードの再利用と参照](shared_node_references.md) |
| 待機・通知 | [条件待ち](retry.md)、[代替分岐の復元](or_else.md)、[選択的起床](selective_wakeup.md) |
| SS-STM | [ログ拡張の検査](ss_growing_logs.md)、[固定容量との短縮比較](ss_growing_logs_bench.md)、[委譲の比較](../../bench/ss-stm/README.md) |
| 版管理 | [枯渇と回復](../../bench/exhaustion/README.md)、[版幅と型サイズ](version_width.md)、[排他保守の測定](rebase.md) |
| 区画・Pool | [区画の回復](d5a_recovery.md)、[固定長との比較](d5a_wm3a.md)、[Pool の測定準備](pool_evaluation.md) |
| 評価基盤 | [一括更新](controlled.md)、[保存と復旧](evaluation_storage.md)、[資源計測](resources.md) |

## 並行実行を調べる

- [履歴の判定と再生](../../crates/stm-conformance/guide.md)では入力、観測と終了理由を照合する。
- [メモリ順序の検証](../../verification/weak-memory/README.md)では基準版、候補と除外範囲を区別する。
- [SS-STM の読取経路](../../verification/ss-pair-ro/README.md)では縮小したモデルと実装の対応を確認する。

比較の条件、論文と元データは[研究資料](../research/README.md)を参照。
