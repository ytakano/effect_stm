# EffectSTM の関連研究と関連ライブラリ

2026年12月19日調査。[実装計画](../../plan/archive/rust_stm_implementation_plan.md)の初版と第10節の拡張候補を対象とする。

実装や検証を始める際は、[作業別の論文索引](papers/README.md)から該当する解説を参照できる。各解説には適用条件、原文のページ、保存版と取得元を記載した。

**Rust でアクセス対象を静的に求める先例は [TORTIS](https://web.mit.edu/ha22286/www/papers/RTSS21.pdf) に、TL2 系と NOrec 系を共通 API で比較する先例は [optx-stm](https://docs.rs/crate/optx-stm/latest/source/README.md) にある。** EffectSTM はソフトウェアトランザクショナルメモリ（STM）のための専用言語（DSL）で、再実行してよい操作を限定する計画である。評価の焦点は、同じ取引をヒープ割り当てなしで複数の方式で実行し、ログの論理容量、試行上限、読み取りの整合性を共通の基準で比較できるかにある。

以下は論文、仕様、公開 API、配布元の実装資料に基づく比較である。EffectSTM の[実装済みの7方式](../../crates/stm-backends/guide.md)は、[標準5負荷の短縮試験](../../bench/README.md)で同じ取引と入力を使える。本測定と移植の進捗は[実装計画の完了欄](../../plan/archive/rust_stm_implementation_plan.md#92-実装順)に示す。既存実装の独立監査や追試は行っていない。個別の資料で確認できない機能の有無や、この組み合わせの新規性は断定しない。

## 近年の STM 研究（2023–2026年）

初版の実験設計に最も直接関係するのは、**更新先が別でも競合する共通時計を扱う DCTL** である。次に読むなら、長い読み取りが失敗し続ける条件を調べた Multiverse と、中止する取引にも一貫した値を見せ続ける µSTM が参考になる。

PPoPP、SPAA、ASPLOS などの会議録、学術誌、arXiv を対象に、STM の同期方式、opacity、取引の合成、実装比較に関係する研究を選んだ。以下では会議・学術誌に掲載された9件と、プレプリント1件を分ける。ハードウェア支援や永続メモリの復旧だけを扱う研究は範囲外とした。節・図番号はリンク先の論文に従う。

### 共通時計を進める費用はどこに現れるか

**Ramalhete・Correia（PPoPP 2024）** [*Scaling Up Transactions with Slower Clocks*](https://ppopp24.sigplan.org/details/PPoPP-2024-papers/6/Scaling-Up-Transactions-with-Slower-Clocks)

TL2 のように更新ごとに共通時計を進めると、別々のセルを更新するワーカーも同じメモリ位置に書き込む。[DCTL の原論文](https://doi.org/10.1145/3627535.3638472)（Algorithms 1–4）では、成功時は時計を読み、再試行時に加算する。別の書き手が残した版は開始時刻より厳密に小さいことを要求し、直前の書き手が自分なら同じ版でも読み取れる。派生方式の DCOTL は書込時の版の条件を緩める。[方式別の検査条件と具体例](papers/dctl.md)を参照。

EffectSTM の `tl2-bounded` は時計予約の CAS を1回に限定する。このため `private-inc` で更新先が完全に分かれていても、時計予約に失敗して取引全体をやり直す場合がある。診断ビルドで **時計予約の失敗数、予約後に中止した件数、成功更新数** を分ければ、同期の競合と版数の消費を切り分けられる。[EffectSTM の DCTL](../../crates/stm-backends/guide.md#dctl) は、遅延書き戻しに合わせて仮読取の前後にロックを検査し、成功更新の最後のロック取得を逐次化点とする。[DCOTL](../../crates/stm-backends/guide.md#dcotl) は未読セルの上書きを許し、既読セルはロック取得前の版と書き手を読取時の記録と照合する。

### 長い読み取りと短い更新を両立できるか

**Coccimiglio・Brown・Ravi（PPoPP 2026）** [*Multiverse: Transactional Memory with Dynamic Multiversioning*](https://ppopp26.sigplan.org/details/PPoPP-2026-papers/26/Multiverse-Transactional-Memory-with-Dynamic-Multiversioning)（[本文、図6](https://arxiv.org/pdf/2601.09735)）

Multiverse は通常の単一版の経路と、旧版を参照できる経路を並行して実行する。中止の履歴などを基に経路を選び、アドレス単位で旧版を保持するかを切り替える。図6では100万キーを入れた木で、1万キーの範囲照会が全操作の 0.01% だけ混じる条件も評価している。更新専用ワーカーを置くと、一部の比較方式は中止回数の上限に達し、照会を完了できないケースがあった。

[EffectSTM の Multiverse](../../crates/stm-backends/guide.md#multiverse) では、競合を経験した作業領域で次の試行を開始すると、読者の開始版を登録する。書き手は登録された読者が使う値をセルごとに最大2世代まで退避する。長い読取が複数の更新をまたげる一方、異なる世代を保護する読者が増えると更新側が履歴不足で中止し得る。

計画の `mixed` は8セルの読取が90%を占める。ここで成功率が高くても、まれに来る長い読取が完了するとは限らない。初版の容量内で次の追加実験ができる。

1. 2口座を一組とし、組内だけで振り替える。読取専用の取引は 1・4・8 組（2・8・16 セル）の全残高を合計する。各組の総額は一定なので、どの読取幅でも正しい合計が分かる。
2. 読取容量を `R=16` に固定し、16セルの読取を低頻度で混ぜる。総ワーカー数を固定したまま更新専用ワーカーの有無を切り替え、実際の更新比率も記録する。
3. 読取幅別と更新について、成功率・p99・試行上限到達率・標本数を報告する。少数の長い読取がすべて失敗しても、全要求の成功率にはほとんど表れない。

これは短い取引で傾向を見る実験であり、論文の大きな範囲照会の再現には DSL とログ容量の拡張が要る。

### 中止する取引にどこまで本体を実行させるか

**Kent・Blelloch・Costa（SPAA 2026）** [*µSTM: A Lightweight and Efficient STM Supporting General Types and Deferred Aborts*](https://doi.org/10.1145/3816782.3819198)（[本文、表1・§5.3–5.4](https://arxiv.org/pdf/2607.18178)、[公開実装](https://github.com/cmuparlay/ustm)）

µSTM は競合しても利用者のコードを最後まで実行させ、書き戻す前に必要なら取引を中止する。多版管理と時計の更新を分割する手法を組み合わせ、中止する取引にも整合したスナップショットを提供する。一般の型を扱うため、書込値の保存領域を確保し、コミット時に値を交換して旧版の回収を遅らせる。著者らの実験では、中止を早めて残りの処理を省いてもスループット向上につながらなかった（図8）。早期中止に `longjmp` を使った比較を含むため、Rust の `Result` で早期終了する計画でも同じ差が出るかは測定が必要である。

EffectSTM は本体を制限し、`read` の失敗をその場で伝播できる。仮に中止を遅らせる場合、C07 の途中観測を守る仕組みに加えて、競合検出後の算術異常や予算切れのどれを最終結果とするかを決める必要がある。旧版を保持するなら固定容量を使い切った場合の動作も必要になる。**中止の遅延だけでは、再試行で I/O が重複する問題は解消しない。**

### 合成・進捗性・評価方法に関する掲載論文

| 論文 | 何を調べたか | EffectSTM との関係 |
|---|---|---|
| Ranjan・Peri・Kapoor、[*NestedBTO*](https://www.sciencedirect.com/science/article/pii/S0304397526004408)（Theoretical Computer Science、2026年10月） | 親の中で複数の子取引を並行実行する閉じた入れ子を扱い、タイムスタンプ順序を使って競合順を保つ整合性条件 CP-CNO を満たす | 初版の補助関数はインライン化され、独立した子取引を持たない。将来の `or_else` でも、逐次的な代替分岐と並行する子取引の履歴を区別する |
| Blelloch・Kent・Wei、[*TLF: Transactional Lock Fusion*](https://doi.org/10.1145/3694906.3743341)（SPAA 2025、[実装と実験手順](https://github.com/cmuparlay/fuse)） | 楽観的ロックを使うデータ構造の探索と保護区間を区別し、複数操作を一つの取引にまとめる。成功時は本体の順に書き戻す | §4.1 の重複をまとめたログでは元の書込列を復元できない。[定理5.1 の前提と適用上の注意](papers/tlf.md)を参照 |
| Pasqualin ら、[*Thread and Data Mapping in Software Transactional Memory: an Overview*](https://link.springer.com/article/10.1007/s10766-025-00796-1)（International Journal of Parallel Programming、2025） | STM が収集する共有・競合の情報から、スレッドとデータの配置を決める手法を整理したサーベイ | 同じ入力でも CPU やメモリの配置で結果が変わる。基準測定では配置を固定し、競合情報による動的な配置変更は別系列で測る |
| Urbán・Fazekas、[*Performance Evaluation of Software Transactional Memory Implementations*](https://www.thinkmind.org/articles/icsea_2025_1_60_10048.pdf)（ICSEA 2025、§VI） | 配線経路を探索する Lee のアルゴリズムで Scala の10通りの STM API と Kotlin の1実装を比較。同じ実装でも API の表現で実行時間に差が出た | JVM での差を Rust の予測値に使うことはできない。生成器を固定して方式を比べる実験と、方式を固定して生成器を比べる実験を分ける理由になる |
| Lopes・Castro・Romano、[*PIM-STM*](https://www.dpss.inesc-id.pt/~dcastro/assets/pdf/ASPLOS24.pdf)（ASPLOS 2024、図4） | UPMEM で STM の方式とメタデータの配置を比較。高競合の連結リストでは NOrec と Tiny 系で中止率が近くても、NOrec は競合を早く検出し中止までの損失時間が短かった | Awkernel への移植では、競合率に加えてどの操作まで実行してから中止したかを確認する。メモリ階層の異なる環境で順位が保たれるとは限らない |
| Ramalhete・Correia・Felber、[*2PLSF: Two-Phase Locking with Starvation-Freedom*](https://doi.org/10.1145/3572848.3577433)（PPoPP 2023） | 読書きロックを用いて二相ロックでの飢餓を防ぐ。競合が続いても個々の取引を進めることを目標にする | [EffectSTM の 2PLSF](../../crates/stm-backends/guide.md#2plsf) は待機と再試行を有限回に制限する。C10 で保持者停止中の打切りと再開後の再利用を確認する。飢餓回避の保証はなく、成功の偏りは別途調べる |

### プレプリントと検証範囲

Kitagawa の [*Formally Verified Lock-Free Software Transactional Memory for Scientific Measurement*（arXiv、2026年8月）](https://arxiv.org/abs/2608.12024) は、計測システムで木構造の部分更新とスナップショットを提供する STM を扱う。TLA+ と TLC で有限構成の状態空間を検査し、共有ポインタ実装のメモリ順序は GenMC で別に調べる。EffectSTM でも、抽象的な履歴の検査と個々の atomic 操作の検査で、対象・仮定・探索上限を別々に報告する参考になる。査読済みの掲載先は今回の調査では確認できなかった。

## 1. 設計判断と近い先行例

| 計画上の問い | まず参照する先行例 | EffectSTM で確認する点 |
|---|---|---|
| 再試行で I/O が重複するのをどう防ぐか（§2–3） | [Haskell STM](https://timharris.uk/papers/2005-ppopp-composable.pdf)、[Rust の stm](https://docs.rs/stm/latest/stm/) | 禁止操作を間接呼び出しも含めて拒否し、成功時だけ結果を外に渡せるか |
| 静的に分かるアクセス先を何に使うか（§3、§8） | [TORTIS](https://web.mit.edu/ha22286/www/papers/RTSS21.pdf) | 実際のセルが束縛時に決まる場合にも、ログ容量の安全な上限を求められるか |
| 方式だけを交換できるか（§2、§5） | [optx-stm](https://docs.rs/crate/optx-stm/latest/source/README.md)、[RSTM](https://www.cs.rochester.edu/research/synchronization/rstm/libraries.shtml)、[GNU libitm](https://gcc.gnu.org/onlinedocs/libitm/Internals.html) | 取引本体を共通化し、ロックや版の格納場所は方式ごとに変えられるか |
| 中止した試行が見た値も整合するか（§6） | [Opacity の定義](https://transact2012.cse.lehigh.edu/papers/attiya.pdf)、[NOrec の検証](https://arxiv.org/abs/1610.01004) | 値を本体へ返した直後を含む各接頭辞を逐次履歴で説明できるか |
| 成功率と実行コストをどう比較するか（§7–8） | [EigenBench](https://ppl.stanford.edu/papers/iiswc10.eigenbench.pdf)、[STAMP-Rust](https://github.com/tud-ccc/stamp-rust) | 入力を固定し、試行の競合と要求の最終失敗を区別できるか |

## 2. トランザクションの表現と副作用

### 再実行を許す境界

Harris、Marlow、Peyton Jones、Herlihy の [*Composable Memory Transactions*（PPoPP 2005、§3）](https://timharris.uk/papers/2005-ppopp-composable.pdf) は、共有変数 `TVar` を操作する `STM a` と通常の `IO a` を型で区別する。`retry` は現状では実行を続けられないことを表し、`orElse` は左の取引が `retry` したときに右を試す。[Scala の ZIO STM](https://zio.dev/reference/stm/stm.md/) も取引を値として合成し、型付きの失敗と条件未成立を区別する。

EffectSTM は Stable Rust 上で `stm_module!` が受理する構文を限定する。たとえば送金額の乱数生成は `bind` の前に一度だけ行い、送金通知は `run` が成功した後に呼び出し側が行う。本体には、そのどちらも表現できる命令を設けない。これで扱えるのは同一要求内の再試行による重複までで、プロセス停止をまたぐ通知の配送保証は別に必要になる。

| 状況 | Haskell STM との対応 | EffectSTM 初版の呼び出し側から見た意味 |
|---|---|---|
| 読んだ版が競合で無効になった | 実装が再実行を管理する | 同じ入力で有限回試行し、使い切れば `RetryLimit` |
| 残高が増えるまで処理できない | `retry` で依存先の変更を待てる | `retry()` または偽の `check` で通常の `run` は `WouldBlock` を返す。[待機対応 API](../user/retry.md) はストアへの更新通知で再確認する |
| この送金を拒否したい | 条件待ちと業務上の失敗を区別する必要がある | 計画の送金例は残高不足を `abort(2)` とし、自動再試行しない |

将来の `or_else` では、左分岐で上書きした既存ログ項目を復元し、両方が待機した場合に左右どちらの依存先が変わっても再開できることを試す。左分岐の書き込みを破棄しても、待機に必要な読み取り情報は残す必要がある。

### 許可する操作をコンパイル時に決める

[C++ Transactional Memory TS の草案 N4514（2015）](https://www.open-std.org/jtc1/sc22/wg21/docs/papers/2015/n4514.pdf) は `transaction_safe` な関数と、その定義内で許される操作を規定する。暗黙のデストラクタ呼び出しも検査対象になる。EffectSTM では同一モジュール内の呼び出しを推移的に調べ、循環、外部関数、任意の Rust 式を拒否する。検証済みの中間表現（TIR）から組み込み型と演算を明示した Rust コードを生成するので、演算子経由の外部呼び出しも検査すべき境界になる。

[Rust の手続き型マクロは展開先の名前解決の影響を受ける](https://doc.rust-lang.org/reference/procedural-macros.html#procedural-macro-hygiene)。G01 では、禁止構文がコンパイルに失敗する例に加え、呼び出し側が `read` や `u32` と同名の項目を定義していても正しいコードが動く例を用意する。コンパイル診断には [trybuild](https://docs.rs/trybuild/latest/trybuild/) が利用できる。外部の `Backend` 実装はこの DSL 検査を通らないため、その副作用と同期処理は別途レビューする。

## 3. Rust の関連ライブラリ

版番号は調査に使った公開資料のもの。リンク先の `latest` は更新される。比較実験に使う際は依存の版、機能フラグ、実装のリビジョンを固定する。

| ライブラリ | 公開資料で確認できる設計 | 計画との比較 |
|---|---|---|
| [stm 0.4.0](https://docs.rs/stm/latest/stm/) | `atomically` にクロージャを渡し、`&mut Transaction` と `TVar` で操作を合成する。I/O を避けることや、エラーを `?` で伝播することを利用者に求める | 副作用の扱いを比較する基準。EffectSTM では任意の本体を渡す経路を閉じ、エラー伝播も生成する |
| [fast-stm 0.7.1](https://docs.rs/fast-stm/latest/fast_stm/) | `stm` の派生。読み書きの記録に使うマップを `hash-registers` で変更できる。`wait-on-retry` で明示的な再試行時に変更を待つ | ログ表現と待機方針の両方が性能に影響する。[OPT2](../../plan/archive/seq_cst_optimization.md) で固定長配列の線形探索と他の候補を比較し、方式間の測定では探索方法を統一する |
| [optx-stm 0.1.2](https://docs.rs/crate/optx-stm/latest/source/README.md) | `tx(mode, closure)` から `Global`（NOrec 系）、`PerObject`（TL2 系）、`Adaptive` を選ぶ。資料では読み書きの集合を `HashMap` で表す | **同名の Global に注意。** 同ライブラリでは共通版を使う方式を指す。計画の `global-try` は本体実行前からストア全体を排他する。計画ではストア生成時に方式を固定する |
| [xstm 0.1.0](https://docs.rs/crate/xstm/latest) | TL2 を採用し、`TVar<T>` の値に `Copy` を要求する。再実行できる処理を書くよう案内している | 格納型の制約と並行読取の同期は別の論点。計画は共有値を `AtomicU32` に絞る |
| [kovan-stm 0.2.3](https://docs.rs/kovan-stm/latest/kovan_stm/) | TL2 系の共通時計とコミット時ロックを使い、旧データの回収を Kovan の `retire` に委ねる | 初版ではセルを再利用せず、値を直接格納する。将来、参照先を差し替える設計に広げる際の比較対象 |
| [church-stm 0.7.0](https://docs.rs/crate/church-stm/latest) | [クロージャの再実行を前提](https://docs.rs/church-stm/latest/src/church_stm/lib.rs.html)に `retry`、`or_else`、非同期実行を提供。`no-std` 構成でも `alloc` を使う | 組込み向けの比較対象。EffectSTM ではアロケータなしでのリンクを試し、同期呼び出しを抜けてからタスクを譲る |
| [effectful 0.3.0 の stm](https://docs.rs/effectful/latest/effectful/stm/index.html) | `Stm<A, E>` を `map` や `flat_map` で合成する。コミットを共通ロックで直列化し、明示的な再試行や検証失敗時にスレッドを譲る | 取引の合成、ロック区間、再試行の契機を分けて比較できる。EffectSTM では条件未成立を呼び出し側で扱う |

[effect-stm-core](../../crates/stm/README.md) の Rust ライブラリ名 `stm` は既存の `stm` パッケージのライブラリ名と重なる。両方を使う比較用ワークスペースでは、[Cargo の依存名の変更](https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html#renaming-dependencies-in-cargotoml)で区別し、生成コードが依存名の変更に対応するかも試せる。

## 4. 静的解析と組込み実行

Shavit と Touitou の [*Software Transactional Memory*（PODC 1995）](https://groups.csail.mit.edu/tds/papers/Shavit/ShavitTouitou-podc95.pdf) はアクセスする場所の列が事前に決まる静的トランザクションを扱った。EffectSTM では引数の集合が既知でも、実際に触るセルと操作順は `bind` の結果や読み取った値に依存する。

Rust で特に近いのが Nord らの [*TORTIS: Retry-Free Software Transactional Memory for Real-Time Systems*（RTSS 2021）](https://web.mit.edu/ha22286/www/papers/RTSS21.pdf) である。[公開実装](https://github.com/mit-ll/TORTIS)は Rust コンパイラを拡張し、`TxPointer`、`TxCell` を介して到達し得る共有オブジェクトを解析してロック処理を挿入する。競合時のやり直しをなくし、ブロッキングを考慮したスケジュール可能性を評価する。

| 観点 | TORTIS | EffectSTM の計画 |
|---|---|---|
| 解析結果の用途 | 同期すべき共有オブジェクトを決める | 必要なログ容量と最長 TIR 経路長 `K` を見積もる |
| 同期を決める場所 | コンパイラの解析とロック用ランタイム | 生成した本体が呼ぶ `Attempt` の実装 |
| 競合の扱い | ロックによる待ちを分析する | 試行数を制限し、要求が失敗して戻る場合も測る |

たとえば分岐の左右でそれぞれ `read(a)` と `read(b)` の一方だけを実行する場合、合流点の和集合は2引数だが、実際に読むセルは1個である。また、直列に両方を読んでも同一セルに束縛されていれば読取容量は1で済む。**静的な上限が容量を超えても、実行時の容量不足は確定しない。** この2例は C02・C03 の境界試験に使える。

El-Shambakey と Ravindran の [*STM Concurrency Control for Multicore Embedded Real-Time Software*（SAC 2012）](https://ssrg.ece.vt.edu/papers/sac12.pdf) は優先度に基づく競合解決方針を仮定し、再試行数や応答時間の上界を導く。計画の `K × max_attempts` が制限するのは要求中の本体の TIR 命令数である。ログ走査、再検証、atomic 操作の実時間、タスクの停止時間は含まれない。

[Awkernel のスケジューラ](https://tier4.github.io/awkernel/internal/scheduler.html)には実行中のタスクをプリエンプトする経路がある。C10 ではロック保持者を止め、競合側が上限で制御を返せるかを確認する。保持者の再開後に新しい要求が成功するかも分けて記録する。これだけでは高優先度タスクが連続して要求を出す場合の飢餓や、締切までの成功を評価できない。

## 5. バックエンドの差し替えと原論文との差

[Rochester Software Transactional Memory（RSTM）](https://www.cs.rochester.edu/research/synchronization/rstm/libraries.shtml) は粗粒度ロックの CGL、シーケンスロックを使う TML、TL2 に基づく LLT などを同じ枠組みで提供する。[GNU libitm](https://gcc.gnu.org/onlinedocs/libitm/Internals.html) はトランザクション用のロード、ストア、ロールバック、コミットを `abi_dispatch` の派生クラスにまとめる。

EffectSTM は `Backend` の関連型でストア、作業領域、試行の表現を分ける。同じ TIR から生成した本体を方式ごとに単相化するため、実際の機械語やスタック使用量は変わり得る。G05 では参照インタプリタや通常経路の命令単位の予算検査が残っていないことを調べ、§7.3 では間接呼び出しとコードサイズも確認する。

| 方式と出典 | 先行方式の要点 | 計画の変更点と検査 |
|---|---|---|
| `global-try` と [RSTM の CGL](https://www.cs.rochester.edu/research/synchronization/rstm/libraries.shtml) | 取引全体を単一ロックで保護し、比較の基準にする | 開始時の強い CAS は1回。ロック保持中も書き込みをバッファに置き、算術失敗時に未反映であることを C01 で確認する |
| `tl2-bounded` と Dice、Shalev、Shavit [*Transactional Locking II*（DISC 2006、§2.1）](https://people.csail.mit.edu/shanir/publications/Transactional_Locking.pdf) | 開始時に共通時計を読み、値の前後で版付きロックを検査する。更新時は書込先をロックし、時計を進めて読取集合を検証する | セル順に各ロックを1回の CAS で取得し、時計予約も1回。読取版を保存し、自己ロック中も取得直前の版と照合する。予約後の中止では時計を戻さずロックの旧版を復元する |
| `norec-bounded` と Dalessandro、Spear、Scott [*NOrec: Streamlining STM by Abolishing Ownership Records*（PPoPP 2010、Listings 2–6）](https://www.cs.rochester.edu/u/scott/papers/2010_ppopp_NOrec.pdf) | 共通番号が変化したら既読値を照合し、仮読みした対象を再読する。更新者は番号を奇数にしてから書き戻す | 読取ごとの再検証は最大1回、更新 CAS は最大2回。無関係な更新後の再読、既読値の変化、奇数のまま停止した更新者を個別に試す |

差が出る例として、試行 A が `x = 1` を読み、試行 B が `x = 2` をコミットし、試行 C が `x = 1` をコミットしてから、A が `y` を更新する場合を考える。他の競合や版数枯渇はないものとする。

- TL2 では `x` の版が変わっているので、A のコミット時検証は失敗する。
- NOrec では A が再検証する時点で `x` が 1 に戻っていれば、その値と整合する新しい時点を採用して更新できる。
- Global Lock では A の実行中に他の更新が成功する順序自体が生じない。

この例は、全方式に同じ競合回数を要求すると、合法な実行まで誤って除外する理由を示す。計画 §6.3 の初期探索は2試行までなので、この例を試すには第2ワーカーが B、C を順に実行する専用のケースを追加する。有限回で打ち切る派生実装については、原方式の進捗性の議論をそのまま適用できない。

## 6. 正しさをどこまで検査できるか

### 読み取り時点の整合性

Guerraoui と Kapałka の [*On the Correctness of Transactional Memory*（PPoPP 2008）](https://kapalka.eu/files/opacity-ppopp08.pdf) は中止した取引の観測にも整合性を要求する opacity を導入した。計画 §6.3 で用いる有限接頭辞の条件は [Attiya と Hans（2012、§4.1、定義11–12）](https://transact2012.cse.lehigh.edu/papers/attiya.pdf) に対応する。各接頭辞で未完了の操作を許される形で補完し、実時間順と全試行の読み取りを説明する合法な逐次履歴を探す。

C07 の例で、初期状態を `(60, 40)` とし、更新は両口座を一度に `(30, 70)` に変える。読取専用の試行が 60 と 70 を受け取ると、その試行を更新の前後どちらに置いても説明できない。後から中止しても、この接頭辞の違反は残る。一方、バックエンドが内部で 70 を仮読みし、検証に失敗して本体に返さなければ、その値は本体の観測に含めない。

### 検査の役割分担

| 検査 | 関連研究・ツール | この計画で判断できる範囲 |
|---|---|---|
| 生成コードの差分試験（G02–G04） | Yang らの [Csmith（PLDI 2011）](https://users.cs.utah.edu/~regehr/papers/pldi11-preprint.pdf) は生成したプログラムを複数のコンパイラで実行して差異を検出する | AOT と参照インタプリタに同じ入力と競合を与え、操作順、エラー位置、予算消費を比べる。両者に共通する DSL から TIR への変換ミスには独立した配列モデル（C09）を使う |
| 有限の並行探索（§6.3） | Guerraoui らの [*Model Checking Transactional Memories*（PLDI 2008）](https://research-explorer.ista.ac.at/record/4384) は仮定の下で検証問題を有限状態に帰着する | 計画の2ワーカー・2セル・実行可能なワーカー間の切替最大2回という境界で探索した履歴を判定する。この境界が任意規模を代表するという証明はない |
| 方式別の形式検証（§10） | Armstrong、Dongol、Doherty の [*Reducing Opacity to Linearizability*（2016）](https://arxiv.org/abs/1610.01004) は抽象化を介して TML と NOrec を検証する。[Khyzha ら（PPoPP 2018）](https://software.imdea.org/~artem/papers/ppopp18.pdf) はトランザクション外のアクセスも含む条件を TL2 に適用する | 原論文のモデルと Rust 実装の対応、追加の中止経路、版数枯渇を明示する。将来セルを解放・再利用する場合には、取引外のアクセスとの関係も再検討する |

[Rust の atomic の仕様](https://doc.rust-lang.org/core/sync/atomic/)では、同期されていない競合アクセスの一方が非 atomic ならデータ競合になり得る。後から版の変化に気づいて取引を中止しても、発生したデータ競合は取り消せない。初版は値とメタデータをともに atomic とし、[`SeqCst`](https://doc.rust-lang.org/stable/core/sync/atomic/enum.Ordering.html) を基準にする。個々の操作に全順序があっても、複数セルの読み取りが同一時点に対応するかは別途検査する。

[Loom の制約](https://github.com/tokio-rs/loom#unsupported-features)には `SeqCst` アクセスを `AcqRel` として扱うことや、一部の load buffering の実行を探索しないことが挙げられている。Loom は補助検査に使い、反例を基準モデルで再確認する。メモリ順序を緩める段階では LLVM IR を扱う [GenMC](https://github.com/MPI-SWS/genmc) も候補になる。Rust 対応は実験的で、使用した LLVM の版と解析対象を記録する必要がある。

## 7. 性能評価と結果の読み方

Hong らの [*EigenBench*（IISWC 2010）](https://ppl.stanford.edu/papers/iiswc10.eigenbench.pdf) は、複数の要因が一緒に変化しやすいアプリケーションから、個別の特性を切り出して測る。計画 §7 の5負荷にもこの考え方を適用できる。次の表は測定前の仮説と、仮説を検討するために必要な観測を示す。

| 負荷の組み合わせ | 読み取りたい差 | 結果を解釈するための確認 |
|---|---|---|
| `private-inc` と `hot-inc` | 更新先の重なりによる追加費用 | 独立セルでも TL2 の時計や NOrec の共通番号は共有する。セル間の偽共有を除き、開始・ロック取得・時計予約・検証の失敗を分ける |
| `read8` と `mixed` の読取要求 | 更新が混じったときの読取性能 | 読取の成功率と遅延を分けて集計し、診断ビルドで再検証回数と走査件数を調べる。両負荷では読み取るセルの分布も照合する |
| `transfer` と `mixed` の振替要求 | 複数セルの更新と読み取りが干渉する条件 | `mixed` の振替は8口座の組内に限られる。読取比率の影響だけを調べる追加実験では、振替先の分布もそろえる |

**競合率と要求の失敗率は分母が違う。** 例えば100要求のうち90件が初回成功し、10件が初回競合後に成功すれば、競合率は `10 / 110 ≈ 9.1%`、最終失敗率は `0 / 100 = 0%` になる。試行上限1と8を比較するときは、成功コミット毎秒、最終失敗率、再試行込みの遅延を併記する。外部ライブラリが内部の再試行数を公開しない場合、その欄は欠測とする。

Harris らの [*Optimizing Memory Transactions*（PLDI 2006）](https://www.microsoft.com/en-us/research/publication/optimizing-memory-transactions/) は重複するログ処理を静的・動的に減らす方法を示した。EffectSTM で同じセルを二度読む場合、ログへの登録を一度にまとめても、二度目の `read` は競合を観測し得る。呼び出し自体を消す最適化では G03 の競合注入位置や G04 の予算切れの位置が変わり得る。生成器の変更はバックエンドを固定して評価する。

アプリケーションに範囲を広げる際は、Cao Minh らの [*STAMP*（IISWC 2008）](https://csl.stanford.edu/~christos/publications/2008.stamp.iiswc.pdf) と Suchert、Castrillon の [*STAMP-Rust*（Bench 2022）](https://cfaed.tu-dresden.de/files/Images/people/chair-cc/publications/2211_Suchert_BENCH.pdf) が参考になる。前者は8アプリケーションを収録し、後者は手作業で Rust 化した版と C から自動変換した版を原版と比較した。[公開コード](https://github.com/tud-ccc/stamp-rust)から一部の処理を固定長の `u32` セルと前方分岐だけで表す場合は、データ表現や取引境界の変更を記録し、元のアプリケーション全体の結果と区別する。

## 8. 実装計画に沿った比較の優先順位

1. **M0–M2 で公開 API と副作用の境界を確認する。** 計画 §2.1 の送金例に外部関数を呼ぶ補助関数を加え、コンパイル時に拒否されることを確かめる。元の送金例では、競合を2回挟んで成功した場合も入力評価と成功通知が各1回になることを確認する。
2. **M3–M5 でアルゴリズムの差を検査する。** 原論文の読取・コミット手順と派生実装の早期中止箇所を対応付ける。値が元に戻る例と C07 を用いて、合法な方式差と不整合な観測を履歴検査器が区別できるか確認する。
3. **M6–M7 で適用範囲を明らかにする。** 初版の3方式は同じ生成器・容量・試行上限で比較する。既存ライブラリとの比較では、待機、動的確保、ログ表現、取引本体の違いを明記して別に集計する。Awkernel ではアロケータなしのリンク、スタック高水位、保持者が停止したときの挙動を記録する。
