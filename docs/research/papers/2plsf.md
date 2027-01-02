# 試行回数の上限と飢餓回避の違い

**2PLSF: Two-Phase Locking with Starvation-Freedom**

Ramalhete・Correia・Felber、PPoPP 2023

[論文索引](README.md) · [実装計画](../../../plan/archive/rust_stm_implementation_plan.md) M3・M6 / C10・§7.3・§10

手元の資料は `pdf/2plsf.pdf`。[取得元](https://zenodo.org/records/7886718/files/2PLSF-zenodo.pdf)

## 論文の要点

二相ロックと読書きロックを組み合わせ、競合する取引の順序を管理する。古い取引が新しい競合相手に負け続ける状況を防ぐ。読者間の競合を減らす実装でも書き手による読者の確認に費用がかかる。

## EffectSTM での使い方

C10 でロック保持者を止めたまま他者が RetryLimit を返せても、成功を保証したことにはならない。長い読取と短い更新を別ワーカーで連続実行し、種類別の成功率・最大連続失敗数・遅延を観測する。

## 適用の限界

進捗性の主張には競合解決規則と実行継続の仮定がある。固定優先度やプリエンプション下の応答時間上限をこの論文だけから導かない。

## 追加確認の場所

pp. 3–5、§2.1–2.6。遅延分布は p. 9、§3.4。
