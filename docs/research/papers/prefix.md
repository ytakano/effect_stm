# 各接頭辞で全試行を同時に説明する

**Transactions are Back—but How Different They Are? Relating STM and Databases Consistency Conditions**

Attiya・Hans、TRANSACT 2012、予備版

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M3 / §6.3・履歴検査器

手元の資料は `pdf/prefix.pdf`。[取得元](https://transact2012.cse.lehigh.edu/papers/attiya.pdf)

## 論文の要点

一つの有限履歴について、許される補完と同等で実時間順を守る合法な逐次履歴が存在することが final-state opacity。履歴の各有限接頭辞がこの条件を満たすときに opacity が成立する。接頭辞ごとに順序の候補は変わり得る。

## EffectSTM での使い方

各接頭辞で実時間順に反しない全順序を列挙する。各試行の読み取りを先行コミットと自分の先行書込から再生し、中止書込は次に渡さない。計画では commit 応答待ちに成功と中止を試す。全候補が消えた最短の接頭辞を残す。

## 適用の限界

同一接頭辞内で試行ごとに別の順序を選ぶと条件が弱くなる。未完了 read に観測していない値を勝手に足さない。呼出・応答の補完規則は検査器のテストで固定する。

## 追加確認の場所

p. 4、§4.1 の定義11・12と脚注2。弱い条件との違いは §4.2・図11。
