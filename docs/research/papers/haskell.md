# 条件待ち、代替分岐と外部効果

**Composable Memory Transactions**

Harris・Marlow・Peyton Jones・Herlihy、PPoPP 2005

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M0–M2 / §3.3・§4.2・§10

手元の資料は `pdf/haskell.pdf`。[取得元](https://timharris.uk/papers/2005-ppopp-composable.pdf)

## 論文の要点

STM と IO を型で分け、共有変数に対する操作だけを取引として合成する。retry は条件の変化を待つ操作。orElse は左が retry したときだけ右を試す。両方が retry したときはどちらの依存先の変化でも起床する必要がある。

## EffectSTM での使い方

初版は条件未成立を WouldBlock で返す。競合と違い自動再試行しない。将来の代替分岐では、左で既存の書込ログを上書きした後に retry させ、右で分岐前の値が読めるか試す。両方が待つ例では片側だけ変更する。

## 適用の限界

ログ長を巻き戻すだけでは上書き前の値を復元できない。待機の開始時には依存の再検証と通知登録の間の取りこぼしにも対策が要る。型による分離を Rust の通常のクロージャが保証するわけではない。

## 追加確認の場所

pp. 4–5、§3.2–3.5。実装は pp. 9–11、§5.3 と §6。
