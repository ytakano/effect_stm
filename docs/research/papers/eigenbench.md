# 取引の長さ、異なるセル数、競合を切り分ける

**EigenBench: A Simple Exploration Tool for Orthogonal TM Characteristics**

Hong ら、IISWC 2010

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M3・M6 / §7.1–7.3

手元の資料は `pdf/eigenbench.pdf`。[取得元](https://ppl.stanford.edu/papers/iiswc10.eigenbench.pdf)

## 論文の要点

取引の長さ、時間的局所性、共有の程度などを独立に動かす合成負荷を作る。読取集合の大きさだけを見ても、少数回しか読まなかったのか、同じアドレスを何度も読んだのかは区別できない。

## EffectSTM での使い方

read8 に対して同じ1セルを8回読む取引を追加すれば、呼出回数を固定してログの長さを変えられる。更新者なしで探索費用を測った後、更新者を追加して再検証を調べる。総読取回数と異なるセル数を両方保存する。

## 適用の限界

合成負荷の結果がアプリケーション全体を代表するとは限らない。生成器が重複 read を消していないことを操作列と逆アセンブリでも確認する。

## 追加確認の場所

pp. 3–4、表 I–III の特性とパラメータ、p. 7 以降の §IV。
