# 再試行の総費用を応答時間に結び付ける仮定

**STM Concurrency Control for Multicore Embedded Real-Time Software: Time Bounds and Tradeoffs**

El-Shambakey・Ravindran、SAC 2012

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M7 / §8・C10・§10

手元の資料は `pdf/realtime.pdf`。[取得元](https://ssrg.ece.vt.edu/papers/sac12.pdf)

## 論文の要点

複数コア上のスポラディックタスクを想定し、動的または固定優先度に基づく競合解決の下で、他のタスクの干渉と取引を再実行する費用を応答時間に含める。どの相手がどれだけ干渉できるかで上界が変わる。

## EffectSTM での使い方

C10 では保持者を止めたときの競合側の終了と、再開後の次の要求の成功を分ける。Awkernel で期限を論じる際は割込み、優先度、コア割当、再要求の方針、ロック区間ごとの費用を記録する。

## 適用の限界

最大試行数は失敗を含む呼出回数の制約。論文の優先度に基づく規則を実装していない構成に応答時間の式だけを転用できない。外側から無限に再要求する運用も別途扱う。

## 追加確認の場所

p. 2 のタスクモデル、pp. 3–6 の ECM・RCM の解析、pp. 6–8 の比較。
