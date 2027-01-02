# 閉じた入れ子の競合順と整合性を扱う雑誌版

**NestedBTO: A timestamp-ordered protocol for parallel closed-nested transactional memory satisfying conflict-preserving closed-nested opacity**

Ranjan・Peri・Kapoor、Theoretical Computer Science、2026年、116211

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) §6.3・§10 / 並行する子取引

**本文未取得。** 公開情報に基づく要点のみ。

## 公開資料で確認できること

並行する子取引の実行を対象に、競合の順を保つ閉じた入れ子の opacity（CP-CNO）を扱う。著者はタイムスタンプによる順序付けと、公平なスケジューラの下での進捗性を報告している。

## EffectSTM での使い方

並行する子を将来追加する場合には、履歴に親 ID、子の開始・終了、親への合流、外部への公開を分けて記録する。通常の試行を並べるだけでは、親の中止による子の結果の取り消しを説明できない。

## 適用の限界

初版の平坦な履歴や逐次的な or_else に直接適用しない。公表要旨だけでは定義の全条件や証明を再構成できない。会議版のページを雑誌版の証明の出典として使わない。

## 追加確認の場所

[出版社の要旨とハイライト](https://www.sciencedirect.com/science/article/pii/S0304397526004408)。雑誌版の全文は未取得。手順の背景は [SSS 2025 の別論文](nestedbto-sss.md) で確認可能。
