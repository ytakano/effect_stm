# 子のコミットを親の外へ公開しない

**NestedBTO: A Timestamp-Based STM Protocol for Closed Nested Transactions with Opacity Guarantees**

Ranjan・Kapoor・Peri、SSS 2025、著者公開原稿

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) §6.3・§10 / 入れ子と代替分岐

手元の資料は `pdf/nestedbto-sss.pdf`。[取得元](https://raw.githubusercontent.com/RanjanNischay/ranjannischay.github.io/b07a5e9cad9c7fb0c62b2b78c4d63dccaeb77585/files/SSS_2025_main__.pdf)

## 論文の要点

取引の親子関係を木として持ち、階層を反映するタイムスタンプで並行する子の競合を調整する。閉じた入れ子では、子が成功した結果は親に合流し、親が失敗すれば外部には残らない。

## EffectSTM での使い方

親が x に書き、子が x を上書きして中止し、別の子が x を読む例で可視性を定義する。親が中止したときに成功済みの子の書き込みが外へ漏れないことも検査する。

## 適用の限界

初版の補助関数には独自のコミット点がない。or_else は順番に候補を試す機能で、並行する子のためのタイムスタンプを直ちに必要としない。雑誌版の CP-CNO の根拠は別に扱う。

## 追加確認の場所

pp. 4–6 の履歴と可視性、pp. 7–10 の §3、pp. 11–15 の評価。[会議版 DOI](https://doi.org/10.1007/978-3-032-11127-2_32)。
