# スレッドとデータの配置を交絡要因として扱う

**Thread and Data Mapping in Software Transactional Memory: An Overview**

Pasqualin・Diener・Du Bois・Pilla、International Journal of Parallel Programming 2025。保存版は arXiv:2206.01359v2

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M6–M7 / §7.2・§8

手元の資料は `pdf/mapping.pdf`。[取得元](https://arxiv.org/pdf/2206.01359v2)

## 論文の要点

STM の実行時に得られる共有や競合の情報から、スレッドとデータの配置を決める研究を整理する。事前計測に基づく配置と実行中に変える配置では、負荷変化への追従と収集・変更の費用が異なる。

## EffectSTM での使い方

private-inc の各ワーカーの CPU 番号、セル値と版付きロックが載るキャッシュライン、共有時計の位置を記録する。隣接セルを離しても意図した共通時計の共有は残る。配置を変える実験では seed とバックエンドを固定する。

## 適用の限界

サーベイは特定機種での最適配置を与えない。統計収集やタスク移動のコストを基準測定に混ぜない。対象機種にない NUMA 等の仮定は置かない。

## 追加確認の場所

公開原稿 pp. 3–5、表1。pp. 9–11、§3.6 以降。 [掲載版](https://doi.org/10.1007/s10766-025-00796-1)。
