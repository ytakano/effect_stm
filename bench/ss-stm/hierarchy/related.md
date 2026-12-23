# 先行研究と候補の選択

今回の比較は同じ更新先を持つ要求の探索と、SS-STM の書込回数を減らす手順を対象にする。
アルゴリズムの優先権調査は未完で、以下の組合せの新規性は未確定である。

| 系統 | 既存研究との関係 | 今回の選択 |
|---|---|---|
| [Flat Combining](https://cris.bgu.ac.il/en/publications/flat-combining-and-the-synchronization-parallelism-tradeoff-3/) | 参加者が要求を公開し、担当者が複数人の操作を処理する。公開リストを調べる費用がある | 更新先ごとに下位語を置く。担当者の排他は集約同士に限定し、単独の書き手との整合性は SS-STM が担う |
| [H-Synch](https://doi.org/10.1145/2370036.2145849) と [階層型 Queue Delegation](https://winsh.me/papers/europar_2014.pdf) | クラスタ間の通信とクラスタ内の通信の費用差、委譲による共有データの移動削減を扱う | ワーカー番号の近い範囲から探索する。番号と NUMA ノードの対応は仮定しない。任意の処理の委譲を許さず、全員に同期的に結果を返す |
| [Software Combining Tree](https://www2.eecs.berkeley.edu/Pubs/TechRpts/1993/Archive/CSD-93-727.pdf#page=13) と [Combining Funnels](https://www.sciencedirect.com/science/article/pii/S0743731500916216) | 操作をまとめて上に送り、結果を分配する発想や動的な合流には先例がある | 今回の増分は直前値に依存する。部分和だけの再集約では各人の返値を復元できない。チケットと部分和の順序列を保つ |
| [Transactional Locking II](https://people.csail.mit.edu/shanir/publications/Transactional_Locking.pdf) と [opacity](https://kapalka.eu/files/opacity-ppopp08.pdf) | 版・ロックに基づく検証と、中止を含む途中観測の制約 | 既存 SS-STM のセル別の版、検証済み DSL、コミット契約を維持。集約方針は版の検証を省略する根拠にはならない |
| [Contention Management](https://www.cs.rochester.edu/u/scott/papers/2005_PODC_CM.pdf) と [Adaptive STM](https://nebelwelt.net/publications/files/11ISPASS.pdf) | 競合時の待機・中止の判断や、実行中の局所統計による方針変更に先例がある | 過去の競合と実際の合流から次の要求群の収集範囲を決める。試行途中の入力や再試行上限は変えない |
| [Transactional Lock Elision Meets Combining](https://apexapps.oracle.com/pls/apex/f?p=LABS%3A0%3A3706989315187%3AAPPLICATION_PROCESS%3DGETDOC_INLINE%3A%3A%3ADOC_ID%3A1037) | トランザクション実行と集約を併用する先行例 | ここでは単独実行も集約もソフトウェアの同一版プロトコルを通す |

## 候補と棄却条件

1. **階層探索**。分岐数 F の範囲を H 段まで広げ、最大 B 人でその場で確定する。
   P=512、F=4 なら 128→32→8→2→1 組。途中段の終了は許す。
   受付の所有権は1回だけ移動し、担当停止で返信できなくなる他人は最大 B−1 人。
   下位8語だけの走査に対し、上位ヒントで空語の読取りが減らない場合や、更新コストで遅くなる場合は上位を標準にしない。
2. **複数の部分列の再集約**。各段で担当者が子の未確定な列を順序付きで連結する。
   同じ更新先、総長 ≤ B、未コミットを親子で合意し、移譲前に親の受入容量を予約する必要がある。
   親が所有した後の単独実行は禁止。根で1回だけ STM 更新し、逆順で返信を配送すれば同じ逐次化点を使える。
   失敗時も列全体に同じ終了理由を返す。各節点で F 個を調べ B 個をコピーすれば経路上で
   O(H(F+B))、全節点に配列を持てば更新先ごとに O(B Σⱼ⌈P/Fʲ⌉)。
   親の停止による待機が H 段に及ぶ。まず単独担当の実測で受付が律速するか調べ、再移譲の実装は保留した。
3. **適応参加**。常時集約と通常実行を基準に、低競合での費用と高競合での失敗率を同時に比べる。
   上限到達率、最悪ワーカー、p99 が悪化する条件では処理率だけを根拠に置き換えない。
   局所探索で同じ更新先の非連続な相手を見逃す場合は、上位探索と長めの公開を試す。

研究上の検証候補は、不変入力の準備を分離できるという DSL の条件と、
所有権を1段に限定した多段探索、1回の取得数と1回の更新数を分けた競合制御との組合せである。
実用性の検証には別の取引、CPU 配置、複数ソケットでの測定、独立した負荷での追試が必要になる。
