# 共有から外した値をいつ通常アクセスに戻せるか

**Safe Privatization in Transactional Memory**

Khyzha・Attiya・Gotsman・Rinetzky、PPoPP 2018

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M0・M4 / §2.1・§6.3・§10

手元の資料は `pdf/privatization.pdf`。[取得元](https://software.imdea.org/~artem/papers/ppopp18.pdf)

## 論文の要点

共有構造から要素を除いた後も、別の進行中の取引がその要素にアクセスし得る。取引と取引外の通常アクセスを含む履歴を考え、クライアントの競合回避の条件と STM 側の保証の関係を分析する。

## EffectSTM での使い方

初版では利用中のセルを再利用せず、ストアを消費した後に値を回収する。将来ポインタや動的な削除を加える際は、削除前に読み始めた試行を止め、通常アクセスや解放が先行できるか検討する。

## 適用の限界

図7 には取引の活動状態やフェンスが関係する。版付きロックが同じでも、これらを省いた実装に同じ結論は移せない。Rust の所有権・データ競合の要件も別途確認する。

## 追加確認の場所

pp. 5–7 の競合と整合性条件、pp. 9–11 の TL2 事例、特に図7。
