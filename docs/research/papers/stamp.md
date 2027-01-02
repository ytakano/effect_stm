# マイクロベンチで欠けている負荷を探す

**STAMP: Stanford Transactional Applications for Multi-Processing**

Cao Minh・Chung・Kozyrakis・Olukotun、IISWC 2008

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M6 / §7・ワークロード拡張

手元の資料は `pdf/stamp.pdf`。[取得元](https://csl.stanford.edu/~christos/publications/2008.stamp.iiswc.pdf)

## 論文の要点

8アプリケーションごとに入力を替え、取引の長さ、共有データへのアクセス、実行時間に占める取引の割合、競合などの幅を持たせる。処理全体のうち並列取引以外の部分が多ければ、コミット性能の改善だけでは全体は速くならない。

## EffectSTM での使い方

初版の5負荷は同期費用を観測しやすい。次に負荷を抽出する際は、元の取引境界、分岐、入力の偏り、取引外の処理、データ構造の表現のどれを維持したか列挙する。

## 適用の限界

固定長 u32 への縮約で動的な探索や割り当てを省略したら、抽出した処理だけの結果として示す。原版の総実行時間とコミット毎秒を直接比較しない。

## 追加確認の場所

p. 3 表 II と各アプリケーションの説明、pp. 5–8 の入力と取引特性の比較。
