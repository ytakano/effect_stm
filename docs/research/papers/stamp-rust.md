# Rust への移植で取引の粒度が変わる

**STAMP-Rust: Language and Performance Comparison to C on Transactional Benchmarks**

Suchert・Castrillon、Bench 2022

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M2・M6 / §3・§7・G05

手元の資料は `pdf/stamp-rust.pdf`。[取得元](https://cfaed.tu-dresden.de/files/Images/people/chair-cc/publications/2211_Suchert_BENCH.pdf)

## 論文の要点

STAMP を手作業で Rust 化した版と C からの自動変換版を比較する。大きな集合を一つの TVar にまとめると、小さな変更のために集合全体のコピーが発生し、独立な要素の更新も同じ変数で競合する場合がある。

## EffectSTM での使い方

同じ送金でも全口座を一つの TVar に入れた版と、口座ごとにセルを割り当てる版では競合範囲が異なる。外部ライブラリとの比較ではセルの粒度、コピー量、計測外の初期化を合わせる。

## 適用の限界

本論文の自動変換は C から Rust への変換。EffectSTM は検証済み TIR からコードを生成する。変換の動機も対象も違うので、論文の言語間速度比から AOT の効果を予測しない。

## 追加確認の場所

pp. 5–8、§3–4 のデータ表現と変換。pp. 9–13、§5 の条件と結果。[コード](https://github.com/tud-ccc/stamp-rust)。
