# なぜ中止した読み取りも検査するか

**On the Correctness of Transactional Memory**

Guerraoui・Kapałka、PPoPP 2008

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M3 / §6.3・C06–C07

手元の資料は `pdf/opacity.pdf`。[取得元](https://kapalka.eu/files/opacity-ppopp08.pdf)

## 論文の要点

コミット済みの効果だけが一貫しても、実行中に矛盾を読めば、本体は存在しない状態に基づいて制御を進める。opacity は中止・未完了を含む取引の観測を、実時間順と両立する逐次的な説明の中に置く。

## EffectSTM での使い方

C07 で (60,40) から (30,70) に一括更新したときに、読者が (60,70) を受けてから中止する履歴を不合格にする。共有データへの仮アクセスと本体に返した応答を区別する。

## 適用の限界

初版の判定で用いる「全有限接頭辞」の定式化と未完了操作の補完は [Attiya・Hans の定義](prefix.md) も参照する。総額が一定という性質だけでは一般の履歴の合法性を判定できない。

## 追加確認の場所

pp. 6–7、§5.1–5.2。グラフによる特徴付けは p. 8、§5.4。
