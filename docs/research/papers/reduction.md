# NOrec の抽象仕様と実装の検証を分ける

**Reducing Opacity to Linearizability: A Sound and Complete Method**

Armstrong・Dongol・Doherty、arXiv:1610.01004v1、2016年

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M5・M6 / §6.3・§10

手元の資料は `pdf/reduction.pdf`。[取得元](https://arxiv.org/pdf/1610.01004v1)

## 論文の要点

粗粒度の抽象操作を定め、その系の opacity と、具体的な操作が抽象系に線形化できることを別に扱う。NORec では読取専用コミット時の再検証を要求しない TMS3 を経由する。抽象系側の Isabelle と、具体化の線形化を有限探索する PAT の役割が異なる。

## EffectSTM での使い方

抽象 read は整合した値の応答か中止と定義し、内部の仮読みや CAS 失敗をどちらへ対応付けるか表にする。再検証回数上限や版数枯渇を追加した場合も、公開済みの読取値を説明できなければならない。

## 適用の限界

論文でも線形化の部分はモデル検査を利用している。Rust のメモリ順序、有限幅の時計、作業領域の再利用、任意規模の実装まで機械証明されたとは扱えない。

## 追加確認の場所

p. 8 の定理11、pp. 14–17 の §5、Listings 3–4 と定理18・19。抽象化の証明とモデル検査の切り分けは p. 14 の §5 冒頭にある。
