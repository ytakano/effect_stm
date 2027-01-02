# 競合した STM 要求の委譲

[effect-stm-delegation の概要（英語）](README.md) · [ドキュメント総合索引](../../docs/README.md)

同じストアを使う複数のワーカーが、競合時に限り残りの試行を1人に任せられる。
`effect-stm-delegation` は64ビット atomic とアロケータを持つ環境で使える。
ターゲットで [SS-STM](../stm-backends/guide.md#固定長の-ss-stm) を直接使う場合は、
`effect-stm` の既定構成を使う。委譲には `features = ["delegation"]`、ホスト待機も使う場合は
`features = ["std"]` を指定する。
`Runtime` の構築は明示的に行う。直接実行だけなら委譲用の領域を確保しない。

非同期タスクではストアを所有する `AsyncRuntime` を使えます。
[Tokio の実行例と Awkernel の接続手順](../../docs/user/async_delegation.md)を参照してください。
以下はストアを借用する同期版 `Runtime` の説明です。

## 送金を実行する

[実行できる送金例](examples/bank.rs)の `bank` は2口座に 1,000 と 500 を持つ。
ルートで `cargo +stable run --locked -p effect-stm-delegation --example bank` を実行すると、
SS-STM による委譲付き実行、排他保守と再開、直接実行、NOrec による委譲付き実行を確認できる。

```rust
use effect_stm::backends::SsStm;
use effect_stm::delegation::Runtime;

let db = bank::Stm::<SsStm>::new()?;
let runtime = Runtime::builder(&db)
    .max_attempts(16)
    .yield_hook(std::thread::yield_now)
    .build()?;
let mut worker = runtime.worker()?;
let call = bank::transfer::bind(&db, 0, 1, 100)?;
let (report, role) = worker.run_report(call)?;
assert_eq!(report.result?, 900);
assert_eq!((report.attempts, report.conflicts), (1, 0));
assert_eq!(role, effect_stm::delegation::Role::Solo);
```

ワーカーが1人の例では最初の試行で成功する。結果だけが必要なら `worker.run(call)?` を使う。
並行時は呼出側がスレッドを起動し、同じ `&runtime` を共有する。各ワーカーはループの外で一度
`worker()` を呼び、その可変ハンドルで1件ずつ同期実行する。
[比較コード](examples/compare.rs)には、登録したハンドルを `std::thread::scope` で各スレッドに渡す例がある。
同じストアで従来の `call.run(&mut cx, policy)` も使える。

| 設定 | 値と効果 |
|---|---|
| `max_attempts(A)` | 必須。初回を含む正の `u32`。1なら全要求を直接実行 |
| `instruction_budget(n)` | 試行ごとの予算。既定256。0も指定可能 |
| `max_delegates(Q)` | 同時登録数の上限。既定255、1〜65,535。1なら委譲を行わない |
| `yield_hook(f)` | 返信を32回確認しても届かないときに呼ぶ `fn()`。`std` の既定は `std::thread::yield_now`。`no_std` で委譲が有効なときは必須 |
| `participation(AdaptiveParticipation)` | 既定。発行元ごとに競合履歴から参加・退出を決定 |
| `delegation(MultiKeyDelegation)` | 既定。競合セルなどの主キーと追加の最大3候補を探索。`SingleKeyDelegation` は主キーのみ |

`build()` は不正な設定や初期領域の確保失敗を返す。
`ConfigError` を網羅的に `match` する場合は、`std` でも `MissingYieldHook` の分岐を含める。
`worker()` は空き ID を割り当てる。`std` 版では必要な返信欄をこの時点で確保し、失敗したら
ID を消費せず `WorkerError::Capacity` を返す。空き枠を取得できなくても `id() == None` のハンドルで直接実行できる。
そのハンドルは途中で枠を取得しない。正常に使い終えたハンドルの破棄で枠が空き、
次の利用者は新しい作業領域・参加履歴で始める。

## no_std での利用

`effect-stm` の `delegation` は `alloc` を含む。`effect-stm-delegation` を直接依存にする場合は
`default-features = false` を指定する。`wait-timing` は `std` を有効にするため、ターゲットでは使わない。

`max_attempts` と `max_delegates` がともに2以上なら、`.yield_hook(platform_yield)` で
返信待ちの関数を指定する。未指定なら `build()` は領域を確保する前に
`ConfigError::MissingYieldHook` を返す。実際に登録するワーカーが1人でも同じ扱いになる。
どちらかを1に設定すると直接実行だけになり、フックを省略できる。
低レベル API でも同じ条件で `Group::new` がエラーを返すため、委譲する場合は
`Group::new_with_yield_hook(adapter, max_delegates, keys, max_attempts, platform_yield)` を使う。

同時にハンドルを保持するタスク数を目安に、実行時に `max_delegates(Q)` を指定する。
`build()` が ID 表と全員分の返信欄を確保し、失敗時は `ConfigError::Capacity` を返す。
登録と返却では割り込みを禁止せず、ロックの解放待ちも追加のヒープ確保も行わない。
登録時は ID 表を一度だけ走査する。通過した位置の枠が並行して返却された場合は、その枠を
使わずに直接実行専用のハンドルを返すことがある。
独自の要求・返値・失敗型を含むランタイムをスレッド間で共有する場合、それらの型には
`Send + Sync` が必要になる。

返信待ちは同期的である。担当者に実行機会を与えられるスケジューラの関数を指定する。
担当者が別の CPU で進行でき、スピンを許容する場合は `.yield_hook(core::hint::spin_loop)`
と明示できる。スピンは実行権を譲らない。フックは通知を伴わないので、必ず自力で
復帰する関数を指定する。優先度の関係などで担当者の進行を保証できない場合や、割り込み
ハンドラからの呼び出しには同期的な委譲を使わない。

## 動的ストアでの委譲と再投入

全8方式で [`#[growable]` のある `pub shared`](../../docs/user/growth.md#ホストでの拡張と回復) に
同じ `Runtime` を使える。`worker.run(call)` と `worker.run_report(call)` は区画を追加しない。
空き不足からの自動拡張には、発行元ごとに `Manager` を用意して
`worker.run_with_growth(call, &mut manager, growth)` を使う。利用例は
[委譲と直接実行の比較試験](../stm-conformance/tests/delegation.rs) にある。

委譲先が空き不足を検出すると、未確定の書込みを破棄し、ロックと区画表の借用を解放して返信する。
発行元は空きを再確認し、必要な場合だけ区画を確保して公開する。再投入する同じ入力には
新たな試行予算を与える。参加履歴には各要求の完了時に1件ずつ記録する。
委譲先に管理者や予約を渡すことはない。区画の借用は毎回の試行で取得し直す。

- 外側の `Err(Error::ForeignStore)` は管理処理を始める前の拒否を表す。
- `GrowthRun` の `user.result`、`user.role`、`user.attempts`、`user.conflicts` は最後の要求に対応する。
  `user_counts` は再投入分を含む合計、`management_counts` は管理要求の合計である。
  `status` が `Complete` でも `user.result` を確認する。公開・取消しの失敗時には直接実行と同じ復旧手順を使う。
- `GrowableError::Shared(e)` は固定容量と同じ `SharedError`、
  `GrowableError::PoolExhausted(s)` は拡張対象の空き不足を表す。
  `effect_stm::SegmentedError::from(s)` から所有者と必要数を確認できる。

## 結果と失敗

`run_report` の外側の `Err(effect_stm::Error::ForeignStore)` は別ストアに結び付けた要求の拒否を表す。
試行数や参加履歴を消費しない。受け付けた要求の `report` は結果、総試行数、総競合数を持つ。
`Role::Solo` は自分の要求だけを実行した場合、`Leader` は他の要求も処理した場合、
`Member` は自分の要求を渡した場合を表す。担当者のレポートは自分の要求の分だけを数える。

- 固定容量の `pub shared` は、合成した取引全体で1要求になる。
  `report.result` と `run` の失敗型は [`effect_stm::dispatch::SharedError`](../stm/src/dispatch.rs)。
  `Stm(effect_stm::Error)` で取引の失敗を、`Container(effect_stm::containers::Failure)` でキューの
  `Empty` や `Full` などを区別する。`run` では事前拒否も `Stm` に入る。
  直接の `call.run` では従来のコンテナ用レポートに診断値も残る。
- 明示レイアウトの値、`Var`、`Array` の要求には `effect_stm::Error` を使う。
  `pub store`、明示的な Arena・Pool 引数はこの委譲の対象外。
  [条件待ち](../../docs/user/retry.md)の登録や非同期実行は従来の API を使う。
- 再試行するのは競合だけである。明示中止は `Aborted(code)`、成立しなかった
  `check` や `retry()` は選択肢を使い切ると `WouldBlock` で終了する。
  `RetryLimit { last }` は上限を使い切った最後の競合理由を持つ。
- `close_waiters()` による受付停止を初回の試行前に検出しても、レポート内で `WouldBlock` を返す。
  この場合は試行数・競合数がともに0で、参加履歴にも加えない。
  初回競合後の再実行前に閉鎖を検出したときは、初回の試行数と競合数が各1回残る。

## 進行と保守

発行元は最初は直接実行し、読取と失敗も含めた完了履歴で[参加を判定](../../docs/spec/delegation/README.md)する。
参加中の更新も初回は発行元で試す。競合時は取得した STM 資源を解放してから、
残り A−1 試行を同じ入力で行う。加入成功後は担当者だけが実行する。
各要求の検証、コミット、返信は独立しており、受付先は正しさの判定に使わない。
SS-STM のバックオフ履歴は実行者に、参加履歴は発行元に属する。

試行上限は返信待ち時間を制限しない。加入後に担当者が止まると発行元も待ち続ける。
FIFO と飢餓回避の保証はない。実行中の panic が巻き戻されるとグループが使用不能になる。
既に届いた返信を回収できる場合を除き、待機側も panic する。全員の終了を確認し、グループを破棄する。
確定済みの値は残り、結果不明の要求を自動再送しない。

版をリセットするときは受付を止め、全要求を終え、ワーカーと `Runtime` を破棄する。
所有者が `db.rebase()` に成功してから新しい `Runtime` とワーカーを作る。
[SS-STM の両版幅](../../docs/user/advanced/rebase.md#いつ止めるか)で確定値を保てる。失敗した要求を再投入する場合は別要求として扱う。

## メモリの見積もり

受付欄は通常は固定部の物理セルごとに1つ用意する。動的ストアでは区画の増減に伴う受付欄の再確保はない。
追加区画内の競合は共通の空き数の欄へ振り分ける。区画表の取得に失敗した場合は前回の競合情報を使わず、
取引から選んだ固定部の候補を使う。`std` では返信欄を必要時に最大16枠ずつ確保する。
`no_std` では ID 表に `8 × ceil(Q / 64)` バイト、返信欄に `Q × size_of::<Slot>()` 相当の領域を
使う。1枠は128バイトの倍数で、要求と返信の型によって大きくなる。既定の255枠では
返信欄だけで最低32,640バイトを使うため、メモリが限られる環境では枠数を明示するとよい。
`allocated_bytes()` は確保済みの配列の容量を合計する。`std` では登録ロックを取る。アロケータの管理分を含まない。
要求の処理中には登録ロックを取らず、委譲用のヒープ領域を追加確保しない。

ワーカーごとの作業領域にはモジュール内の対象取引の最大ログ容量が必要になる。
登録前に `runtime.worker_bytes()` を調べ、構築・移動・呼出時の一時領域を含めて
タスクのスタック容量を決める。予算を下げても、枠を超えたハンドルでも、
この領域は小さくならない。引数や返値が大きな取引は別モジュールに分けると、
小さな取引の共通要求・返信型も小さくできる。
[比較と資源計測](../../bench/ss-stm/README.md)には大小の取引が混在するときの差も示した。
計測用の `wait-timing` feature では `Role::Member` の直後に `last_reply_wait()` で
加入後の返信受領と試行数の合算までの経過時間を取得できる。
