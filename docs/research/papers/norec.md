# 再検証後に仮読みを捨てる理由

**NOrec: Streamlining STM by Abolishing Ownership Records**

Dalessandro・Spear・Scott、PPoPP 2010

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M5 / §5.3・C06–C07

手元の資料は `pdf/norec.pdf`。[取得元](https://www.cs.rochester.edu/u/scott/papers/2010_ppopp_NOrec.pdf)

## 論文の要点

共有の偶数番号は安定状態を示す。値を仮読みした後で番号が変わっていたら、同じ偶数番号の間に既読集合の全値を照合する。成功すれば新しい時点へ移れる。更新者は CAS で奇数を確保し、書き戻し後に次の偶数を公開する。

## EffectSTM での使い方

既読の x は不変で、仮読み中の y だけ他者が更新した例を作る。再検証が保証するのは既読の x であり、まだログにない y は再読と番号確認が要る。内部の古い候補値を C07 の観測に含めず、返した値を記録する。

## 適用の限界

原典のループを読取ごとに再検証1回、更新 CAS 最大2回に制限する。値が一度変化して戻ったときは検証に通り得る。TL2 と同じ中止回数を期待しない。

## 追加確認の場所

pp. 3–4、Listings 2–6。入れ子は p. 8、§5.1。
