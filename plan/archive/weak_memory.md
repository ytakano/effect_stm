# WM1　メモリ順序を変更する候補と検証設計

> [保存資料](../README.md) · 当時の計画と記録です。本文中の作業指示や未完了項目は現在の予定に含みません。

[実装計画第6.3節](rust_stm_implementation_plan.md#メモリ順序の検証と最適化)の判定単位は
**方式 × 版幅 × 変更箇所 × ストア × 対象操作**とする。
[OPT10 の基準版](../../bench/opt/precision.md#wm1-に渡す構成)は VW4
（`cf691ff3ef7b96a63188926e50ffcef112793445` の `crates` 木
`4e708b53c61e89857b04880b2540d9f4c119664a`）。
線形ログ探索、生成規則、予算検査、診断の有無、版幅とストア配置を対でそろえる。
OPT の実験用特殊化は入っていない。既定の実装を保ち、実験用コピーに毎回一つのパッチを当てる。
本書は検査すべき条件を示す。WM2 で実際に到達した分岐、境界と判定は
[検証記録](../../verification/weak-memory/README.md)で確認する。
以下の DCTL・DCOTL の位置と幅は[ID 拡張後](exhaustion.md)のもの。旧 WM2 は両幅で writer が U だった。
ID 64 の固定長・区画版は再検証まで WM3 の対象から外す。

## 1. 共通のイベントと変更点

[atomic.rs](../../crates/stm-backends/src/atomic.rs) と
[32 ビットの version](../../crates/stm-backends/src/lib.rs#L27)、
[64 ビットの version](../../crates/stm-backends/src/wide.rs#L83) を次のように展開する。
`U` は AtomicU32、`V` は現行の既定で AtomicU64、`version32` の32ビット型で AtomicU32。
同じストアで V の幅を混ぜない。値は両幅とも U。SC は SeqCst を表す。

| モデルのイベント | 共有アクセスと順序 |
|---|---|
| L、D | `load` と `Writer::load` は SC load。D は `candidate` の SC load（U）で、まだ読取応答ではない |
| S、P | `store` と `Writer::store` は SC store。下表で選んだ P の全動的実行だけを SC から Release に変更する |
| C+、C− | `cas`、`Writer::cas` は強い compare_exchange。C+ は期待値を読んで新値を書く SC RMW、C− は不一致値だけを読む SC load。両順序を維持し、偽失敗を許さない |
| OR、AND | `set_bit`、`clear_bit` は U の SC fetch_or、fetch_and。旧値を返り値として使わなくても RMW として残す |
| Z | `reset` は観測器を通さない排他保守中の SC store |

初期化を含め位置と書込イベントに別々の ID を付ける。同じ数値でも読取り元を区別する。
`Step` の引数だけでは位置、順序、同じ ID の再公開や RMW の旧値を復元できない。
特に `Writer` の自他ラベルは記録用で、比較には実 ID を使う。セルの writer のみ [writer_step](../../crates/stm-backends/src/dctl/writer.rs) で区別する。
診断版と通常版、Native と試験用の観測器で同じ呼出しに達する。観測器による同期は弱メモリモデルに加えない。

| パッチ ID と P の実装位置 | 位置と変更後の値 | 固定長への適用 | 区画版への適用 |
|---|---|---|---|
| [global](../../crates/stm-backends/src/global.rs#L212) | `release` の lock (U) ← 0 | 取得後の全終了 | 同左 |
| [tl2](../../crates/stm-backends/src/tl2.rs#L372) | `publish` の各 lock (V) ← wv << 1 | 更新成功 | 更新成功 |
| [norec](../../crates/stm-backends/src/norec.rs#L277) | `commit_with_limit` の seq (V) ← 次の偶数 | 更新成功 | 更新成功 |
| [dctl](../../crates/stm-backends/src/dctl.rs#L518) | `publish` の各 writer (V) ← me、OVERWRITE=false | 更新成功 | 更新成功 |
| [dcotl](../../crates/stm-backends/src/dctl.rs#L518) | 同じ呼出しで OVERWRITE=true のみ | 更新成功 | 更新成功 |
| [2plsf-release](../../crates/stm-backends/src/two_plsf.rs#L435) | `release` の各 writer (U) ← 0 | 更新成功、失敗時の取得済み分 | 失敗時の取得済み分のみ |
| [2plsf-segmented](../../crates/stm-backends/src/two_plsf.rs#L495) | `publish_segmented` の各 writer (U) ← 0 | 到達しない | 更新成功のみ |
| [multiverse](../../crates/stm-backends/src/multiverse.rs#L470) | `publish` の seq (V) ← 次の偶数 | 更新成功 | 更新成功 |

Global Lock は版幅共通。他の各行は V=32、64 を個別に検査する。U の P でも V が変わる。
区画版には固定部だけを更新する管理要求も含む。2PLSF の二つの P を併用した結果は単独試験から推定しない。
共通の store 全体、値、読取、CAS、ビット更新、保守、ホストの順序は変えない。
1 試行で変更する store 数はストア全体の lock・seq では最大 1、セル単位では書込容量 W 以下。
初回込み A 試行ならそれぞれ最大 A、A×W。セル数 N、読取容量 R、ワーカー数による追加走査、
CAS、共有領域、ワーカー別作業領域の増加はない。ロック保持時間や実行時間への効果は未測定。

[Layout](../../crates/stm-backends/src/layout.rs) の固定長 `()` では検査済み添字で配列を引く。
`Segments<G>` は固定部と区画内の位置を区別し、区画内は Guard または管理用 View から借用する。
`destinations` と `lookup` は非空の書込ログについて全宛先を確定し、参照を公開の終了まで保つ。
2PLSF の区画更新では読取ロック解放先も先に確定する。
自己の未確定書込を読む場合は D を発生させない。共有読取は検査とログ記録に成功して初めて応答を返す。
読取専用では更新用の P を通らない。Global Lock の解放は読取専用でも必要になる。

## 2. 方式ごとの順序と禁止観測

表中の操作は左からプログラム順に行う。P を読取り元にする SC load または SC RMW の読取側は
Acquire を含み、P より前の書込みがその後の読取りに happens-before で先行する。
この関係は P より古い書込みを読んだ場合や、確認の前に済ませた仮読取りにはそのまま使えない。
各方式で後者もモデルに残し、SC 全順序から P が外れたときの違反を探す。

| 方式と実装 | 読取・取得・公開のモデル | 必要な関係と禁止する観測 |
|---|---|---|
| [Global Lock](../../crates/stm-backends/src/global.rs#L171) | lock=0 から C+(0→1)、D または書込記録、成功なら全値 S、P。C− は Begin 競合 | 次の C+ は直前の解放を読む。同時に二人が保持する、解放後の取得者が直前の更新の一部だけを読む、失敗者の値が残ることを禁じる |
| [TL2](../../crates/stm-backends/src/tl2.rs#L245) | clock、各 lock は V で初期 0。L(clock)=rv、L(lock)・D・L(lock) が同じ未ロック版で版≦rv。昇順に L・C+(下位ビットを立てる)、全取得後 L・C+(clock+1) で wv を予約、既読 lock を L で再検証、全値 S、全 lock に P | 新版を前後で確認しながら旧値を返す、旧版のまま更新途中の値を返すことを禁じる。自己取得分も保存した旧版と読取版を比較し、古い読取りからの更新を防ぐ |
| [NOrec](../../crates/stm-backends/src/norec.rs#L184) | seq は V で初期 0。L で偶数 s、D・L(seq)。不一致なら L(偶数)・全既読値 D・同じ偶数 L の後に候補を捨て D・L し直す。更新は C+(s→s+1)、全値 S、P(s+2) | 新しい s を取得後に古い値を返す、前の候補を再利用する、同じ偶数の検査を通って異なる更新の値を混ぜることを禁じる |
| [DCTL](../../crates/stm-backends/src/dctl.rs#L439) | clock は V で初期 1、writer (V) と version (V) は初期 0。L(clock)=start。L(writer) で MAX を拒否、D、同じ writer を L、L(version)。自分または版 < start を要求。昇順に L(writer)・C+(writer→MAX)・L(version)、保存した組にも可視性を要求。既読の組を再検証、L(clock)、各値 S・版 S、全 writer に P | P が値と版を公開する。同一 ID の再登場、同一時刻の別 ID、時計取得後の競合を含めて検査する。読取応答が一つの逐次履歴に収まらない、自己ロックの直前に他者が更新した既読値で確定することを禁じる |
| [DCOTL](../../crates/stm-backends/src/dctl.rs#L462) | DCTL と同じイベントで、取得後の保存した組に対する可視性条件だけを省く。未読セルへの上書きを許す | 同じ時刻に別 ID が上書きしても、既読セルでは writer と版の双方を検証する。先に読んだ値に基づく更新の喪失を禁じる |
| [2PLSF](../../crates/stm-backends/src/two_plsf.rs#L339) | readers、writer は U で初期 0。読者は L(readers)、新規なら OR、L(writer)=0、D。再読は既存の権利で D。昇順に C+(writer 0→自ビット)、L(readers) で他者なしを確認。全値 S、全 writer 解放、読者 AND、参加解除 | OR と writer 検査、C+ と readers 検査の交差で双方が相手を見落とすことを禁じる。解放を読む次の読者・書き手へ値を渡す。昇格中の読取権消失、解放途中の混在、参加枠再利用後の古い権利も禁止 |
| [Multiverse](../../crates/stm-backends/src/multiverse.rs#L414) | seq、from は V で初期 2。L(seq)=偶数 start、通常は D・L(seq)=start。更新は C+(start→start+1)、読者枠 L、保存先を全件計画、必要な旧版の from・until (V) と値 (U) を S、各現値 S・from S、最後に P(start+2) | P が履歴と現値をまとめて公開する。新しい偶数で未完成の履歴を採用する、保護中の区間を再利用する、異なる開始版の値を返すことを禁じる |

DCTL・DCOTL では writer の再確認直後に他者が更新し、最後の版だけが新しくても、
writer が自分なら更新前に読取応答を直列化できる場合がある。内部の組の違いだけでは違反としない。

### 競合、中止、再利用

- Global Lock の `release` は公開先の解決失敗、明示中止、Drop も通る。active で二重解放を防ぐ。
  TL2 のロックまたは時計 C−、版枯渇、検証・宛先解決失敗では取得済みだけを旧版 S で戻す。
  予約した時計は戻さない。NOrec の開始奇数は失敗。更新 C− の後は全既読値を再検証して
  上限を調べ直し、あと 1 回だけ CAS できる。奇数取得後に失敗可能な処理を残さない。
- [DCTL・DCOTL の ID 発行と競合](../../crates/stm-backends/src/dctl.rs#L140)では幅ごとに両方式で共有する
  NEXT_ID (V、初期 1) に L・C+(+1)。作業領域作成時に最大 64 回、未発行なら begin ごとに 1 回。
  発行器が V の最大値なら CAS 前に WriterIdExhausted で終了する。C− は開始競合。取得や検証の失敗時は旧 writer を S で復元する。競合時には最終試行でも clock の
  L・CAS(+1) を行い、C− でも他者が進めている。上限なら枯渇を返す。成功時には時計を進めない。
- [2PLSF の参加](../../crates/stm-backends/src/two_plsf.rs#L136)は active (U) の L・CAS で
  32 枠から 1 ビットを最大 4 回で取得する。最初の競合で clock (V、初期 1) の L・CAS(+1) を
  最大 2 回行い、旧値を announced[枠] (V) に S。相手の順位、権利、順位を再確認する。
  書き手の C− は相手ビットを返す。追加確認は最大 4 回。待機用ビットだけを外し、現在のセルで
  取得後に失敗した writer は [write_lock の S](../../crates/stm-backends/src/two_plsf.rs#L415) で戻す。
  それ以前の取得分は `release` で戻す。新規読取記録の失敗でも読者ビットを外す。
  最後に順位を 0 にし active から自ビットを AND で消す。
- [Multiverse の登録](../../crates/stm-backends/src/multiverse.rs#L153)は競合後の試行で
  readers[8] (V) に CAS(0→start)。C− は次枠へ進み、満杯・開始奇数・再確認不一致は開始競合。
  登録中は L(偶数 seq)、現版または履歴 2 枠の区間 [from, until) の検索、D、同じ seq の L。
  書込みに移ると登録を S(0) で解除し start を再確認する。更新 C− では seq を戻さない。
  C+ 後の退避先不足・宛先解決失敗は無書込みで旧偶数を S、登録が残れば解除する。
- 全方式で失敗理由、確定値、残存する権利・ログを照合する。競合だけを同じ入力で上限内に再試行する。
  初回 begin も数え、上限到達や非競合エラー後は別要求で同じ作業領域を使い直す。
  読取専用、明示中止、暗黙の中止、容量・添字・予算・算術の失敗も確認する。

## 3. 区画版で追加するイベント

[区画表](../../crates/stm-alloc/src/lib.rs#L83)の公開語 current は **両幅とも AtomicU64**。
上位 32 ビットが表世代 g、下位 32 ビットが公開区画数 K。ヘッダの TABLE_GENERATION、
PUBLISHED、予約番号、epoch、リンク、ノード世代、使用額の各半語は別々の U で、
それぞれ第2節の STM 操作に展開する。表世代と時計とノード世代を同一視しない。
以下の L、S、CAS、RMW は明記した借用管理を除き SC を維持する。

| イベントと位置 | 順序と同期 | 禁止する観測・失敗時の扱い |
|---|---|---|
| A 登録 [acquire・register](../../crates/stm-alloc/src/lib.rs#L173) | L(current)、K が 0 なら empty_users、それ以外は末尾の users (AtomicUsize) を L、C+(n→n+1)、L(current) で両フィールドを再確認。生の Store の排他取得は C+(0→MAX) | 飽和・C−・世代または K の変化で開始を拒否。再確認前に実体へ触れない。K が元に戻っても遅れた登録は不成立。登録済みなら解除する |
| B 開始 [begin_pinned](../../crates/stm-alloc/src/pool.rs#L102) | PoolStore は A 後、方式の begin、ヘッダの表世代を STM で読み g と照合。既読集合にも残す | 新ヘッダと旧表が食い違えば abort し本体に入らない。旧表と整合する既存試行はその表の範囲だけを使う。生の Store にはこのヘッダ検査がない |
| E 利用終了 [Guard](../../crates/stm-alloc/src/lib.rs#L130) | セル借用を保持して書戻し・失敗時の復元まで行い、Guard の Drop で users を fetch_sub(1)、排他なら S(0) | 解除後の旧表の再利用、同じ試行での表再取得、先に利用者数を減らしてからの復元を禁じる |
| R 予約 [reserve](../../crates/stm-alloc/src/pool/growth.rs#L370)・[body](../../crates/stm-alloc/src/pool/growth/program.rs#L356) | 管理用 View(K) で空き、上限、予算、既存予約を検査し RESERVED、EPOCH、予約額を STM で確定。キーは所有者・区画 ID・epoch | 不足解消なら予約不要。二重予約、別ストア・古いキーの使用、予約だけで K が増えることを禁じる |
| I 初期化 [prepare](../../crates/stm-alloc/src/pool/growth.rs#L517)・[allocate](../../crates/stm-alloc/src/pool.rs#L262) | 予約を保ち管理試行外で high_water (AtomicUsize) を L。再追加なら history の世代を復元し、非公開の Vec にセルと方式別メタデータを構築 | 部分初期化を公開しない。割当・初期化失敗では途中のバッファを破棄して取消しへ進む |
| T 仮置き [once](../../crates/stm-alloc/src/pool/growth/program.rs#L71) | 未使用の末尾を排他借用、issued (TryMutex 内の u32) を検査付きで進め、Vec を移して借用を解く。公開者だけが View(K+1) で開始 | 仮置きと公開を区別する。候補世代は失敗後も戻さない。通常試行が予約枠に到達してはならない |
| H 公開コミット [finish](../../crates/stm-alloc/src/pool/growth/program.rs#L184)・[body](../../crates/stm-alloc/src/pool/growth/program.rs#L396) | キー、予約、旧 K、旧 g を検証し、空き管理、FREE、PUBLISHED、新世代、使用額、予約解除を一括更新。history の容量等も確認してから第2節の commit を実行 | H 失敗なら管理用の借用終了後に仮置きを take し同じ Prepared に戻す。公開語は不変。再公開か取消しを選べ、取消し失敗なら再開権を残す |
| Q 切替 [once](../../crates/stm-alloc/src/pool/growth/program.rs#L158) | H 成功後、初追加なら履歴を追加し high_water を S、最後に S(current=(新世代,K+1))。これを読む A に I、T、H が先行する | H と Q の間にも A・B が走る。新 K を返した読者が初期化前の値を返す、旧 K で新しいリンクをたどることを禁じる |
| Q− 論理回収 [trim_once](../../crates/stm-alloc/src/pool/growth/program/trim.rs#L130) | 予約なし・空の末尾と世代・空き管理等を検査し、切離しと新しいヘッダを STM で確定。世代履歴保存、retiring (AtomicBool) を S(true)、S(current=(新世代,K−1)) | 失敗なら旧表を保つ。切替後の新規利用者から末尾を隠す。旧 Guard の保持中に実体を解放しない |
| F 実体解放 [detach・try_reclaim](../../crates/stm-alloc/src/pool/growth/program/trim.rs#L241) | 切替後に対象 users を L、0 かつ排他借用成功で take。管理ロックを解き Vec を破棄した後で retiring を S(false) | 使用中なら Retired のまま解放を延期する。遅い A は再確認で失敗する。再回収の競合、二重解放、破棄完了前の再追加を禁じる |

管理試行ごとに `issued.try_lock()` で予約・公開・取消し・論理回収・実体の取外しを直列化する。
保持者の解放は次の取得に先行する。競合や poison は該当 API のエラー経路に進む。
管理操作の間の初期化、実体の破棄、通常試行はこのロックの外で進む。通常試行は poison の確認だけで
管理者と同期したと仮定しない。history と中断した権利 pending はそれぞれ別の TryMutex で保護する。
[管理用 TryMutex](../../crates/effect-stm-sync/README.md) は下記の排他借用を1回試し、競合なら待たずに返す。
`try_with` とガードの `with` では、管理処理からの unwind 時に poison を SC で記録してから借用を解放する。
区画表の公開語、利用者数、STM の値と版の順序は SC を維持する。
退役中に通常試行は残存部分を利用できる。退役を一度に一つに制限し、それより長い表の利用者は
既に退去しているため、末尾ごとの users で旧表の利用を追跡できる。

実体は通常の `Option<Vec<_>>`。借用を管理する
[atomic_refcell 0.1.14](https://docs.rs/atomic_refcell/0.1.14/src/atomic_refcell/lib.rs.html)
の AtomicUsize には共有借用の fetch_add(Acquire) と fetch_sub(Release)、
排他借用の CAS(成功 Acquire、失敗 Relaxed) と解放 store(Release) がある。
借用の成立と寿命を省いたモデルで非 atomic な実体の安全性まで判定しない。
ストア構築時の所有者 ID 発行（NEXT、AtomicUsize、try_update の成功・失敗とも SC）は
試行開始前に完了し、既存の異なる ID をモデルに与える。発行自体の競合・枯渇はこの境界外とする。

## 4. 排他的保守と再開

[保守の契約](counter_rebase.md)に従い、呼出し側が新規受付を停止し、読者・書き手・管理者を
全て合流させる。各終了から join の復帰へ、保守完了から再開するワーカーの開始へ同期させる。
別の再開機構を使う場合も同等の happens-before が必要になる。排他借用を得るだけで他スレッドの
終了を観測したとは仮定しない。保守の前後を別の履歴とし、直前の確定状態を次の初期状態にする。

| イベントと実装 | 確認する状態と効果 |
|---|---|
| 退避・検査 [park・maintain](../../crates/stm-alloc/src/pool/growth/maintenance.rs#L148) | 未完の予約・準備・取消しを park し、所有者を排他借用。管理ロック、空表を含む全 users=0、借用なし、退役なし、表・履歴・ヘッダ・退避権・準備済み区画と全公開区画を検査する |
| 固定部と区画の Z | [TL2](../../crates/stm-backends/src/tl2.rs#L127) はロックなしで clock と lock を 0、[NOrec](../../crates/stm-backends/src/norec.rs#L111) は偶数 seq を 0。[DCTL・DCOTL](../../crates/stm-backends/src/dctl.rs#L352) はロックなしで clock を 1、版と writer を 0。NEXT_ID は維持 |
| 登録と履歴の Z | [2PLSF](../../crates/stm-backends/src/two_plsf.rs#L248) は参加・順位・読者・書き手なしで clock を 1。[Multiverse](../../crates/stm-backends/src/multiverse.rs#L277) は偶数 seq・読者なしで seq と現版 from を 2、履歴の区間と値を 0。Global Lock は対象外 |
| 再開 [resume_growth](../../crates/stm-alloc/src/pool/growth/maintenance.rs#L117) | 失敗時は変更前の状態で停止を維持。成功時に残る権利を一度だけ取り出し、追加または取消しを終えて受付を再開する。枯渇した要求を自動再投入しない |

固定長単独でも方式別の検査を Z の前に完了する。区画版では固定部の保守後、公開区画のメタデータを
一括して戻す。準備済み区画は初期状態を検査する。確定値、表世代、ノード世代、回収済み世代履歴、
参照の有効性を保持する。保守前の試行・借用を再開する経路、失敗後の部分リセットを禁止する。

## 5. 検査手法と適用範囲

基準は [Rust の atomic アクセス](https://doc.rust-lang.org/std/sync/atomic/index.html#memory-model-for-atomic-accesses)
が参照する C++20（consume を除く）の
[データ競合と順序](https://timsong-cpp.github.io/cppwp/n4861/intro.races)、
[atomic の順序規則](https://timsong-cpp.github.io/cppwp/n4861/atomics.order)とする。
幅の異なるアクセスは重ならず、各位置の幅と同一性は固定する。生成命令、特定 CPU、進捗性は判定対象外。

1. **Z3 4.13.4 の有限モデル**で全候補の読取り元と禁止観測の両立を調べ、式を SMT-LIB で残す。
   [実装](../../verification/weak-memory/smt/memory.py)は 2 スレッド、フェンスなし、SC の読取と RMW、
   SC または Release の書込みを対象とする。位置ごとに初期書込みを 0 番として変更順序 mo を全順序化し、
   各読取りの読取り元 rf を 1 件選ぶ。RMW は自身の直前の変更を読む。C− は不一致を条件とする読取りへ展開する。
   プログラム順と同期辺から相手のどのイベントまでが先行するかを伝播し、happens-before の循環を排除する。
   SC RMW は Acquire と Release の両方を持つので、連続した RMW を介した公開も伝播する。
   同一位置では先行する読書きより古い変更を読ませず、後続の書込みの順位を進める。
   SC イベントだけの全順序に strongly happens-before と同一位置の coherence-ordered-before を課す。
   P に SC 順位を与えない。整数で版を表す場合、上限内と分かる値だけに結果を限定する。
2. **[GenMC](../../verification/weak-memory/genmc/README.md) の RC11** では全方式の公開を C の atomic に写し、CAS の成否、ロック取得、検証、復元の分岐を含む小さなプログラムを探索する。
   TL2 の C05〜C07 と再試行、Global Lock の表切替、2PLSF の権利の交差、
   [NOrec・Multiverse](../../verification/weak-memory/sequence/README.md)の再検証・履歴、
   [DCTL・DCOTL](../../verification/weak-memory/owner/README.md)の書き手と版の再登場を調べる。
   既知の弱い公開例と正しい公開例で到達を確認する。C への転記、LLVM IR と RC11 の差があるため、
   Rust に対する結論には上記の規則で実行の可否を照合する。
3. **[Loom 0.7.3](../../verification/weak-memory/loom/Cargo.toml)** は全方式の単一セルの公開の補助検査に使う。
   [同版の README](https://docs.rs/crate/loom/0.7.3/source/README.md) によれば SC アクセスを AcqRel 相当で扱うため
   偽陽性があり、load buffering の一部を探索できず見落としもある。反例は rf、mo、同期辺と SC 順序を再検査する。
4. **Rust 実装の回帰**では基準版と単独候補に
   [第6.1〜6.2節](rust_stm_implementation_plan.md#61-共通テスト)の共通・方式別試験と[版幅ごとの検査](../../crates/stm-conformance/README.md#版幅ごとの回帰試験)を適用する。
   実装のスケジューラは SC の交代列を再生できるが、追加の同期が弱い実行を隠し得る。
   共有ログを加えない C07 も併用する。SC の列数を弱メモリ探索の件数に加えない。

### 対象履歴と判定

- [固定長の初期境界](../../crates/stm-conformance/tests/opacity/explore.rs#L18)は 2 ワーカー、2 セル、
  各 1 試行、各最大 3 読書き。C05 は (0,0) の先頭を二人が加算し、双方が旧値を読んで成功する履歴を拒否。
  C06 は (1,1) から相手が 1 なら自分を 0 にして双方成功する書き偏りを拒否。
  C07 は (60,40) と (30,70) の両方向の更新で、読者が二つ目の値を受け取った時点で合計 100 を要求する。
  後で中止する (60,70) を負例にし、合法な前後の組も到達確認する。読取専用と書込み破棄の組も含める。
- [D4 の 13 ケース](../../crates/stm-conformance/README.md#区画版の有限探索)は FreeList、固定 14 語と
  各 4 語の 1〜2 区画、最大 22 語、各 1 試行。区画横断更新と読取・中止、二書き手、push・pop、
  予約中の再利用、公開・失敗注入と検査読者を対象にする。表世代と K、K=2 なら新区画全 4 語を確認する。
  追加で旧読者の離脱と新読者の登録、仮置き後の失敗・取消し・再公開、論理回収と遅い登録の交差を調べる。
  DCTL・DCOTL の同時刻競合後の再読などは初回込み 2 試行に広げ、単発の件数と分ける。
  [回収の履歴](../../crates/stm-conformance/trim_history.md)と[保守前後](../../crates/stm-conformance/README.md#区画版の保守を挟んだ検査)も別に記録する。
- SC の基本探索では途中交代 2 回まで。初回選択と終了による交代は含めない。弱メモリでは
  同じ初期状態でも rf が異なり得るため交代列だけで制限しない。実時間の順序は呼出し・応答で判定し、
  観測用に追加した同期を言語モデルの根拠にしない。
- **各有限接頭辞**で呼出し、応答、試行 ID と終了理由を追跡する。未応答の commit は成功・中止の
  両方を許し、他の未完了試行を中止で補完する。実時間順を保つ試行の全順序を列挙し、
  先行コミットの確定状態と自分の先行書込みから全ての成功した読取応答を再生する。
  D のみの値は要求せず、中止・進行中の試行が既に返した値を必ず含める。中止書込みを後続に渡さない。
  候補がなくなった最短の接頭辞、初期状態、分岐、rf、mo、SC 順序と同期辺を保存し、実装に対応する反例を回帰に残す。

固定した成功経路だけを展開した式では、未展開の C−、再検証、待機、履歴退避、失敗と再利用の安全性を判定できない。
区画を単に異なる 2 位置に写すと A〜F、ヘッダとリンクの検証を失う。管理操作だけを抜き出すと
通常試行との競合や方式固有の公開途中を失う。これらの縮約、固定値、故障注入、試行数、ループ上限、
版幅の抽象化、空き管理の違いは操作ごとに明記する。反例がない場合も、対象の違反が必ずモデルに写る根拠か、
省略経路を覆う独立の論証が必要である。

WM2 では構成ごとにツールと版、設定、コマンド、入力、到達分岐、完了件数、時間・メモリ、打切りと未検証部分を残す。
正例の到達、負例の検出、探索完了を区別し、反例あり、未到達、打切り、範囲内に未検証経路が残る構成は
[性能比較](rust_stm_implementation_plan.md#711-メモリ順序の最適化の評価)から除外する。
固定長の結果を区画版に、片方の版幅を他方に、有限の履歴を任意の入力や反復回数に拡張しない。
