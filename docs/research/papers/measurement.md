# モデルと実装のどの層を確認したか記録する

**Formally Verified Lock-Free Software Transactional Memory for Scientific Measurement**

Kitagawa、arXiv:2608.12024v1、2026年8月、プレプリント

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M6 / §6.3・§10

手元の資料は `pdf/measurement.pdf`。[取得元](https://arxiv.org/pdf/2608.12024v1)

## 論文の要点

計測用の木構造で部分木のスナップショットと更新を提供する。下層の原子的共有ポインタと上層の木の操作を分け、上層では下層の性質を仮定する。有限の TLA+ 構成を TLC で検査し、C11 系のメモリ順序を GenMC でも調べる。

## EffectSTM での使い方

EffectSTM でも TIR と AOT の一致、履歴の合法性、atomic 操作の順序制約を別の検査結果として保存する。各結果にモデル化した処理、抽象化した処理、スレッド数、探索の上限を付ける。

## 適用の限界

木の部分更新と固定長セルの STM では仕様が異なる。有限構成の状態空間を全探索しても無制限の入力や全 Rust 実装についての証明にはならない。

## 追加確認の場所

pp. 4–6 の木の更新、pp. 7–9 の TLC・GenMC、特に一般化の限界。
