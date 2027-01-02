# 文書の再編と API 境界の明確化（Issue #2）

再編前の Markdown 203 件の内訳は、入口 2、クレート 10、移植 3、利用・検証・研究資料 61、
計画 49、計測 50、論文 16、形式検証 9、エージェント用スキル 3。
ルートからたどれなかった研究案と作業指示も履歴として保持する。

- [応用提案](applications01.md)と[適用先調査](applications02.md)
- [評価の共通案](application_evaluation.md)、[Honeycomb](honeycomb_evaluation.md)、
  [確率的グラフ書き換え](stochastic_graph_rewriting.md)と[評価案](stochastic_graph_rewriting_evaluation.md)
- [当時の実行指示](prompt.md)

## 移行手順と完了条件

1. D1　追跡中の Markdown と HTML の相対リンク、見出し、到達性を検査する。
2. D2〜D3　開発者向けの作業索引と現行仕様を整備し、過去の計画を読まずに開発できるようにする。
3. D4〜D5　利用ガイドと検証記録、研究資料を分ける。既存の実行例、測定値、検証範囲を保存する。
4. D6　既存の計画を履歴として保存する。未採用の案や未実施の実験を現在の予定には含めない。
5. D7〜D8　英語の入口と開発規則を整備し、生成された取引と SPI の違いを rustdoc にも示す。
6. D9　文書検査、実行例、再公開された API の説明、レビュー結果を照合する。
