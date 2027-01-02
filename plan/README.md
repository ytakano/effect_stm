# 設計・実装の履歴

EffectSTM の基本設計と実装は完了している。**現在、進行中の計画や残作業はない。**
利用方法は[利用ガイド](../docs/user/README.md)、保守は[開発ガイド](../docs/developer/README.md)と
[現行仕様](../docs/spec/README.md)から確認する。

以下は当時の判断、見積もり、実験条件をたどるための資料である。
「次の作業」、未チェックの項目、実行指示、期限はいずれも当時の記述であり、現在の作業指示として扱わない。
未実施の実験や未採用の提案も含む。実測の有無と範囲は[検証記録](../docs/validation/README.md)や
[研究資料](../docs/research/README.md)で確認する。今後の開発は明示された依頼や個別の Issue に従う。

## 実装全体と移植

- [Rust向けSoftware Transactional Memoryの設計レビューと実装計画](archive/rust_stm_implementation_plan.md)
- [文書の再編と API 境界の明確化（Issue #2）](archive/documentation.md)
- [ベアメタルでのプリエンプション制御とローカル IRQ マスク（#12・#13）](archive/baremetal_execution_control.md)
- [ベアメタルと Awkernel の検証条件](archive/awkernel_evaluation.md)

## DSL と共有データ構造

- [EffectSTM DSL 拡張案 1〜4](archive/dsl_extensions.md)
- [DSL の等値比較と順序比較（C1〜C5）](archive/dsl_comparison.md)
- [DSL の浮動小数点型](archive/dsl_floating_point.md)
- [DSL の8・16ビット整数（S1〜S4）](archive/dsl_small_integers.md)
- [DSL の値型とトランザクションの入出力](archive/dsl_value_types.md)
- [列挙型のノード](archive/enum_nodes.md)
- [長い取引のための反復とレジスタ再利用](archive/long_transactions.md)
- [名前付きノード参照](archive/node_references.md)
- [Issue #5　区画を追加できる Pool の改訂設計と実装計画](archive/segmented_pool.md)
- [共有状態 DSL の設計と移行計画](archive/shared.md)
- [共有 Deque・Queue の固定長配列要素（#46）](archive/shared_container_arrays.md)
- [共有 Deque の添字アクセスと部分更新（#47）](archive/shared_deque_index.md)
- [shared DSL の型付きローカル変数とループ引継ぎからの移行](archive/shared_local_variables.md)
- [shared DSL の世代付き参照と明示的な解放（#54）](archive/shared_node_references.md)
- [I18　合成可能なトランザクション対応データ構造](archive/transactional_containers.md)
- [I27　公開セル API の廃止と型付き Layout への移行](archive/typed_layout.md)
- [固定長の Arena と Pool に構造体を格納する設計](archive/typed_nodes.md)

## 並行制御、待機、最適化

- [非同期要求委譲の設計と検証](archive/async_delegation.md)
- [Issue #7　32・64ビット STM カウンタの排他的リセット](archive/counter_rebase.md)
- [版枯渇時の復旧と DCTL・DCOTL の書き手 ID](archive/exhaustion.md)
- [同じ試行で代替分岐を選ぶ `or_else`](archive/or_else.md)
- [条件待ちを伴う `retry()` と Rust の非同期実行](archive/retry.md)
- [待機容量のポート移管と選択的起床](archive/selective_wakeup.md)
- [弱メモリ検証前の最適化（OPT1〜OPT10）](archive/seq_cst_optimization.md)
- [ワーカーごとに拡張する SS-STM のログ（#48）](archive/ss_growing_logs.md)
- [SS-STM と競合時の要求委譲（Issue #36）](archive/ss_stm.md)
- [取引を解析して同時に書き込むセルの版をまとめる](archive/ss_version_groups.md)
- [SS-STM の版共有を導入した後の改善計画（Issue #42）](archive/ss_version_groups_followup.md)
- [STM の版幅選択と両幅の排他的リセット](archive/version_width.md)
- [WM1　メモリ順序を変更する候補と検証設計](archive/weak_memory.md)

## 測定と研究案

- [Honeycomb と確率的グラフ書き換えの評価計画](archive/application_evaluation.md)
- [EffectSTMの応用提案](archive/applications01.md)
- [EffectSTM の適用先調査](archive/applications02.md)
- [ベンチマークの時計と計測の影響（#38）](archive/benchmark_clock.md)
- [固定長ストアでの STM と Mutex の比較](archive/controlled_evaluation.md)
- [次の作業と実験の完了条件](archive/experiment_schedule.md)
- [Honeycomb の辺反転と並列メッシュ改善の評価計画](archive/honeycomb_evaluation.md)
- [Linux の生成コード・資源・区画・メモリ順序の検証条件](archive/linux_evaluation.md)
- [HX90 での I19・I20 の予備測定記録](archive/overnight_evaluation.md)
- [論文用評価計画](archive/paper_eval.md)
- [区画版 Pool の空き管理と区画管理の評価](archive/pool_evaluation.md)
- [Honeycomb と確率的グラフ書き換えの評価を実行する Goal](archive/prompt.md)
- [STAMP の選定とアプリケーション別の測定計画](archive/stamp_evaluation.md)
- [EffectSTM による確率的グラフ書き換えの並列化案](archive/stochastic_graph_rewriting.md)
- [確率的グラフ書き換えアルゴリズムの評価計画](archive/stochastic_graph_rewriting_evaluation.md)
- [版共有の推論と短縮 K-means による比較](archive/vg_rlar.md)
