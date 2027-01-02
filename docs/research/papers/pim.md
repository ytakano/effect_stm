# 中止率が近くても中止までの損失は異なる

**PIM-STM: Software Transactional Memory for Processing-In-Memory Systems**

Lopes・Castro・Romano、ASPLOS 2024

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M5–M7 / §7.3・§8

手元の資料は `pdf/pim.pdf`。[取得元](https://www.dpss.inesc-id.pt/~dcastro/assets/pdf/ASPLOS24.pdf)

## 論文の要点

UPMEM で STM の方式やメタデータの配置を変える。高競合の連結リストでは NOrec と Tiny 系の中止率が近くても、NOrec が検証で競合を早く見つけた分、中止した試行に費やす時間が少なかった。低競合では読取時のメモリアクセス数の違いも効いた。

## EffectSTM での使い方

診断ビルドで開始、読取、ロック、時計、検証のどこで競合したかを分ける。同じ F/A でも、開始直後の失敗とログ全体を作った後の失敗で費用が違う。ログ走査件数と再検証回数も対応させる。

## 適用の限界

当該実験のメモリ階層と同期命令は Linux や Awkernel の SMP と異なる。順位や改善率を移さず、費用の分解方法を使う。

## 追加確認の場所

pp. 4–6、§3.2 のアルゴリズム。pp. 8–10、§4.2・図4 の内訳。
