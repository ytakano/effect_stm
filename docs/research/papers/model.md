# 2ワーカー・2セルから何を一般化できるか

**Model Checking Transactional Memories**

Guerraoui・Henzinger・Jobstmann・Singh、PLDI 2008、ISTA 公開原稿

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M3・M6 / §6.3・モデル検査

手元の資料は `pdf/model.pdf`。[取得元](https://research-explorer.ista.ac.at/download/4384/5054/IST-2012-74-v1%2B1_Model_checking_transactional_memories.pdf)

## 論文の要点

スレッドの対称性、取引と変数への射影、単調性などの構造的性質を満たすモデルに対し、小さな問題への帰着を示す。そこから参照遷移系との関係を検査する。保存原稿の安全性の条件には abort consistency という用語が使われている。

## EffectSTM での使い方

初版は2セル・各1試行・切替上限2などの制約下の実装探索。完走と打切りを分け、選択列、セル、試行数、切替回数を残す。容量エラーや版数枯渇を含む新しい系でも射影が成り立つかは別の課題。

## 適用の限界

例えばセルを消すと ReadFull が発生しなくなる。小規模な探索が成功しただけで定理の前提は確立しない。安全性と公平性を仮定した進捗性の主張も分ける。

## 追加確認の場所

pp. 4–5、§3.4 の TL2 モデル。pp. 5–6 の P1–P4 と定理1。進捗性は p. 9、§6。
