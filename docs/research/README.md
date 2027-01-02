# 研究資料と再現手順

[総合索引](../README.md) · [機能別の検証記録](../validation/README.md)

## 論文と原典

- EffectSTM の設計と STAMP 8 アプリの評価を読む。[日本語 PDF](../../paper/ja/main.pdf)と[英語 PDF](../../paper/en/main.pdf)を参照。
- 図表と入力を照合する。[日本語版の実験データ](../../paper/ja/README.md)と[英語版の生成手順](../../paper/en/README.md)を参照。
- 研究背景を調べる。[関連研究](related_work.md)で研究上の位置付けを把握し、[論文索引](papers/README.md)から原典との相違点や PDF の復元方法を確認する。

## 測定の目的から探す

| 目的 | 手順・結果 |
|---|---|
| 測定手順と記録の受入条件を確認する | [ベンチマーク](../../bench/README.md)、[測定機の設定と復帰](../../bench/hx90.md) |
| 論文の実験を追跡する | [入力と評価手順](../../bench/paper/README.md)、[レビュー記録](../../bench/paper/review.md) |
| 旧系列と比較する | [STAMP 4アプリ](../../bench/stamp/README.md)、[版共有の比較](../stamp_version_groups.html) |
| SS-STM の実装変更を調べる | [委譲](../../bench/ss-stm/README.md)、[ログ探索](../../bench/ss-stm/pair_ro/README.md)、[拡張時の版共有](../growable_version_groups.html)、[既定化と書戻し](../default_version_groups.html) |
| 実装間の費用を調べる | [制御実験](../../bench/evaluation/README.md)、[最適化の比較](../../bench/opt/README.md)、[コンテナ](../../bench/containers/README.md)、[スナップショット](../../bench/snapshot/README.md) |

系列ごとにコード、入力、実行環境、測定区間と集計単位を確認する。
短縮試験、予備測定、本測定を区別し、別系列の測定値を一つの比較組に混ぜない。

## 結果を読むときの注意

論文の実験では、HX90 で各アプリの最大規模の入力を最後まで処理した。7ワーカーでは
SS-STM の完了時間の中央値が8本中6本で単一の Mutex を下回った。
[未完了と時計検査の内訳](../../paper/ja/data/study/README.md)と
[適応的な要求委譲の評価](../../bench/paper/delegation.md)も参照。

旧系列の STAMP 4アプリでは、過去の4,648件と追加の456件から[464組](../../bench/ss-stm/version-groups/comparison.csv)を比較した。
版共有を使った K-means と Labyrinth は、各2入力、1・3・5・7ワーカーの全16条件で過去の SS-STM の処理率を上回った。
Intruder と Vacation はセル別の版を使う。

[既定化の評価](../default_version_groups.html)では、拡張ストアの直接実行16条件中13条件で通常版の処理率を上回った。
7ワーカーの定常 Deque と、2ワーカーで非同期待機と委譲を併用した List では p99 が延びた。
[設定と再現手順](../../bench/ss-stm/defaults.md)に条件ごとの判断材料がある。
