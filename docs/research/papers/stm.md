# 静的なアクセス列とログの静的上限

**Software Transactional Memory**

Shavit・Touitou、PODC 1995

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M0・M2 / §2.1・§3.1・C02

手元の資料は `pdf/stm.pdf`。[取得元](https://groups.csail.mit.edu/tds/papers/Shavit/ShavitTouitou-podc95.pdf)

## 論文の要点

対象はアクセスする場所の列があらかじめ定まる静的取引である。複数の場所の所有権を管理し、他の実行主体が競合相手の処理を助けることで、停止した主体への依存を避ける設計を扱う。

## EffectSTM での使い方

EffectSTM が静的に求めるのはセル引数の保守的な集合。左右どちらか一方を読む分岐と、二つの引数を同じセルへ束縛する場合を分けて試す。どちらも静的な個数2に対し実消費1になり得る。

## 適用の限界

実行経路と実セル列が動的に変わるため、そのまま所有権を先取りする根拠にはならない。初版は他者の取引を引き継ぐ仕組みを持たない。

## 追加確認の場所

pp. 1–3 の対象モデルと pp. 4–7 の所有権・競合時の処理。
