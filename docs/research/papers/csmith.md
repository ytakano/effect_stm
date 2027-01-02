# 比較可能な入力だけを生成する差分試験

**Finding and Understanding Bugs in C Compilers**

Yang・Chen・Eide・Regehr、PLDI 2011

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M2 / §6.4・C09・G02–G04

手元の資料は `pdf/csmith.pdf`。[取得元](https://users.cs.utah.edu/~regehr/papers/pldi11-preprint.pdf)

## 論文の要点

Csmith はランダムなプログラムを作り、複数のコンパイラによる結果を突き合わせる。未定義動作や実行結果が一意に定まらない要素を生成時に避け、差異が本当に不具合を示すようにする。

## EffectSTM での使い方

TIR と固定入力、試行番号・操作番号ごとの競合、予算を対にして参照実行と AOT へ渡す。途中の write の後に加算が失敗する例では、最終残高が同じでも write の有無と abort の順を比較する。

## 適用の限界

同じフロントエンドを使う二つの経路は同じ誤変換を見逃す。C09 の配列モデルを独立に保つ。並行ベンチで観測した試行回数の差は、そのまま差分試験の失敗にはできない。

## 追加確認の場所

pp. 2–5、§2 の生成戦略と制約。具体的な誤変換は §3.7。
