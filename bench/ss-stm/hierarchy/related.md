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

## loss の新規性の調査（2026-12-23）

**新規性の候補は、各ワーカーが試行上限で失敗した要求の件数を使い、後続要求を全域集約へ早期に参加させる規則にある。**
対象は [SS-STM のホスト実験](design.md)で、不変の15セルと同一の更新先を使う要求を最大8件まとめる。
通常実行と集約実行は同じ版検証とコミット手順を使う。失敗した要求はすでに終了しており、集約で救済しない。

### どの情報が判断を変えるか

[実装](../../../crates/stm-bench/examples/ss_stm_paths/hierarchy/budget.rs)は、通常経路の重ならない32要求ごとに、
競合で失敗した試行の総数 C と、最終結果が `RetryLimit` の要求数 L を区別する。
最初の高競合窓で C ≥ 64 かつ L ≥ 8 なら、次の要求から全域集約に入る。
高競合が2窓続いたときは[共通規則](../../../crates/stm-bench/examples/ss_stm_paths/hierarchy.rs)が優先し、
2窓目の C が64〜95なら近傍、96以上なら全域に入る。

試行上限 A に対し C ≥ A × L が成り立つ。A ≥ 8 なら早期参加の L ≥ 8 は C ≥ 64 を含意する。
この範囲では C の下限は追加走査の省略に役立ち、早期参加の可否は L だけで決まる。A = 4 では両条件が効く。

例えば A = 8 の最初の窓で、残り16件はいずれも初回成功とする。
以下は[境界試験](../../../crates/stm-bench/examples/ss_stm_paths/hierarchy/tests.rs)の考え方を拡張した例である。

| 競合した16要求の内訳 | C | L | loss | breadth | fixed96 |
|---|---:|---:|---|---|---|
| 8件が上限到達、8件が2回競合後に成功 | 80 | 8 | 全域 | 全域 | 確認待ち |
| 16件が5回競合後に成功 | 80 | 0 | 確認待ち | 全域 | 確認待ち |

競合の総数と競合を経験した要求数を両方そろえても、上限到達の分布で判断が変わる。
この例が示すのは判断の違いまでで、次の窓で集約が有利になるかは実測を要する。

### 近い先行研究

| 一次資料 | 既に示されていること | loss との違い |
|---|---|---|
| Kogan・Lev [Transactional Lock Elision Meets Combining](https://doi.org/10.1145/3087801.3087838)（図1・§2） | HCF は単独実行、公開、集約、ロック下の処理を段階的に試す。複数操作を一つのハードウェアトランザクションで処理できる | 当該操作の進行に応じて段階を進める。完了済み要求の L で後続要求の参加を決める規則は示していない |
| Calciu ほか [The Adaptive Priority Queue with Elimination and Combining](https://arxiv.org/pdf/1408.1021#page=10)（§5.2） | HTM で10回中止した操作をサーバーに委譲し、その割合も報告する | 上限に達した本人の操作を完了させる。委譲率を次の要求群の参加判定に使う手順は示していない |
| [US20160299798A1](https://patents.google.com/patent/US20160299798A1/en)（図4〜7） | 直近 k 取引の再試行成功率を試行回数の調整に使い、HTM の成功・失敗などから HTM とロックを選ぶ | 再試行の成否を将来の制御に利用する発想に先例がある。切替先は同一更新先の要求集約とは異なる |
| Payer・Gross [adaptSTM](https://hexhive.epfl.ch/publications/files/11ISPASS.pdf) | スレッドごとの移動窓で直近64取引の中止率を求め、書込み方式を切り替える | 観測量は中止率で、制御対象は書込みの反映時期 |
| Lim [Reactive Synchronization Algorithms for Multiprocessors](https://publications.csail.mit.edu/lcs/pubs/pdf/MIT-LCS-TR-664.pdf#page=54)（p.54）と Shavit・Zemach [Combining Funnels](https://people.csail.mit.edu/shanir/publications/SZ-funnels.pdf)（§3） | 前者は待ち時間から集約木へ移り、合流数から戻る。後者は各処理者が局所観測で集約の幅や深さを選ぶ | 適応的な集約参加や局所的な探索範囲の選択にも先例がある。観測量が L と異なる |

公開論文・技術報告・公開特許公報を対象に、transactional memory、flat combining、adaptive delegation、
retry budget、fallback rate、abort history などを組み合わせて調べた。上表の範囲で同一の規則は確認できなかった。
網羅的な優先権調査や特許性の判定は行っていない。閾値の数値、局所統計、集約処理自体を独立の新規性とは扱わない。

### 次の比較で棄却できる仮説

[保存済みの対比較](pressure/paired.csv)では18人集中、A = 8 で `fixed96` より処理率が高いのは5巡中5巡、
上限到達率も改善したのは3巡。A = 16 では上限到達率の改善は5巡中0巡。
[実験条件](budget/README.md)は単一CPU機種・限定した取引で、参加時期の違いによる効果は分離していない。

次は、同じ頻度で早期参加するよう調整した競合総数だけの方式と比較する。
調整用の入力で C の閾値を選んで固定し、未使用の入力で参加頻度、成功要求毎秒、上限到達率、最悪ワーカーの到達率、p99を対比較する。
診断では各候補が同じ窓で下す判断と、その後の実行結果を分けて記録する。
参加頻度をそろえると改善が消える場合、L が参加すべき窓を選び分けたという仮説は支持されない。
