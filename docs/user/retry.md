# 条件が成立するまで待つ取引

空のキューから仕事を取り出したい場合は、`pop_front()` の前に `retry()` を呼ぶ条件を書く。
ガードのない `pop_front()` は空なら `Empty` で終わる。満杯のときに生産者を待たせるには
`push_back` の前に `check(queue.len() < 8)` を置く。条件が偽なら `retry()` と同じ動作になる。
複数のキューを優先順に調べるときは [`or_else`](or_else.md) を使う。
左の条件未成立で右へ進んでも、待機登録や再投入は発生しない。両方が空なら取引の先頭から
両枝で読んだ共有セルに依存して待ち、通知後は左から選び直す。

## ワーカーで待つ

既定の SS-STM で `std` を有効にし、同時に待つ人数を `waiters(n)` で指定する。
通常の `worker.take()` は条件が偽なら `WouldBlock` を返す。
スレッドを休ませるときは `worker.wait().take()`、タスクを休ませるときは
`worker.wait_async().take().await` を呼ぶ。

```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod jobs {
        pub shared { queue: Queue<u32, 8> }
        pub transaction take() -> u32 {
            check(queue.len() > 0);
            queue.pop_front()
        }
        pub transaction put(value: u32) -> u32 {
            queue.push_back(value);
            queue.len()
        }
    }
}

fn main() {
    let db = jobs::builder().waiters(1).build().unwrap();
    let mut worker = db.worker();
    worker.put(42).unwrap();
    assert_eq!(worker.wait().take().unwrap(), 42);
}
```

この例ではすでにキューに値があるので、待機枠を消費せずに取引が完了する。
空の場合は、別のワーカーが値を入れるまで待つ。
[非同期の例](async_delegation.md#ワーカーで拡張と待機と委譲を組み合わせる)では読取りと書込みを並行して実行する。

### 取引が `retry()` を使わない場合

`wait()` と `wait_async()` は、取引が条件未成立を報告したときだけ待機枠を使う。
`retry()` を直接書かなくても、`check(...)` が偽なら同じように待つ。

| 空のキューで実行する取引の本体 | `worker.take()` | `worker.wait().take()` と `worker.wait_async().take().await` |
|---|---|---|
| `queue.pop_front()` | `Empty` | `Empty`。枠が埋まっていても条件を待たない |
| `check(queue.len() > 0); queue.pop_front()` | `WouldBlock` | 枠を取得して再確認し、まだ空なら通知を待つ |

`Full` や算術エラーも条件待ちにはならない。委譲の返信待ちや区画追加後の再投入は別に発生し得る。
`WouldBlock` は直接実行では `ExecutionError::Transaction(Failure::Stm(Fault::WouldBlock))`、
委譲を有効にしたときは `ExecutionError::Dispatched(SharedError::Stm(Error::WouldBlock))` になる。

条件の再確認を含めて再投入は1呼出しにつき最大64回で、
時間制限はない。枠不足や再投入上限は `client::ExecutionError::Wait` で受け取る。
取引自体を `wait` や `wait_async` と名付けた場合、待機対応ワーカーでは
`worker.wait().wait()` のように呼ぶ。待たずに同名取引を実行するには `bind` と `run` を使う。
この場合は自動拡張と委譲を経由しない。
待機方法、上限、通知先を個別に制御したい場合は、以下の API を使う。

## 1枠のイベントループ

[最小構成](getting-started.md#最小構成)の `effect-stm` に `features = ["std"]` を指定する。
このページの Rust 例はそれぞれ単独の `src/main.rs` として実行できる。
この例はタスクを一つずつ実行し、消費者が待っている間に生産者の通常の `run` を進める。

```rust
use effect_stm::{Policy, WaitPolicy, stm_module};
use effect_stm::backends::SsStm;
use effect_stm::host::HostWait;

stm_module! {
    pub mod jobs {
        pub shared { queue: Queue<u32, 8> }
        pub transaction take() -> u32 {
            if queue.len() == 0 { retry(); }
            queue.pop_front()
        }
        pub transaction put(value: u32) -> u32 {
            check(queue.len() < 8);
            queue.push_back(value);
            queue.len()
        }
    }
}

fn main() {
    use effect_stm::WaitPoll;

    let port = HostWait::with_capacity(1).unwrap();
    let db = jobs::Stm::<SsStm>::new().unwrap().with_waiters(port);
    assert_eq!(db.wait_capacity(), 1);
    assert_eq!(db.wait_buckets(), jobs::CELLS.next_power_of_two());
    let mut consumer = jobs::Context::<SsStm>::new();
    let mut producer = jobs::Context::<SsStm>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let wait = WaitPolicy::max_resubmissions(2);
    let call = jobs::take::bind(&db).unwrap();
    let WaitPoll::Pending(pending) = call.poll(&mut consumer, policy, wait) else {
        panic!("expected an empty queue");
    };
    assert_eq!(pending.stats().retries, 2);
    let put = jobs::put::bind(&db, 42).unwrap();
    assert_eq!(put.run(&mut producer, policy).result, Ok(1));
    let WaitPoll::Ready(report) = pending.resume() else {
        panic!("expected the only queued item");
    };
    assert_eq!(report.error, None);
    assert_eq!(report.last.unwrap().result, Ok(42));
    assert_eq!(report.stats.resubmissions, 2);
    assert!(db.into_values().queue().eq([]));
}
```

## 実行方法を選ぶ

| 束縛した取引の呼出し | 戻り値と使い方 |
|---|---|
| `run(&mut cx, policy)` | 従来の報告。条件未成立は `WouldBlock`。待機登録はせず、待機対応ストアで更新を確定すれば依存する待機者に通知する |
| `poll(&mut cx, policy, wait)` | `WaitPoll::Ready(report)` または `Pending(handle)`。一度イベントループへ戻り、起床時に `handle.resume()` する |
| `run_wait(&mut cx, policy, wait)` | `ParkPort` が休止と起床を担当する。呼出しスレッドを休止してよい場合に使う |
| `run_async(&mut cx, policy, wait).await` | `WakerPort` が現在のタスクの Waker を保管する。初回 poll から実行し、待機中は executor に制御を返す |

既定のストアに待機領域はない。ストア構築後、共有やハンドルの取得より前に
`with_waiters(port)` を呼ぶ。ポートが提供する起床先の数を `db.wait_capacity()` で確認できる。
1件の待機呼出しは、初回の条件未成立後に枠を取得し、再投入中も含めて終了まで同じ枠を使う。
実行中に枠は増えない。必要数は同時に待つ呼出しの数で見積もる。
共有状態 DSL と `pub store` では `bind` を使う。`explicit-layout` のハンドルを使う取引では
既定ストアに `bind`、待機対応ストアに `bind_wait` を使う。後者でも通常の `run` を使える。
作業領域は待機中もその呼出しが借用する。別の仕事には別の `Context` を使う。
待機ハンドルを消費するか Future を破棄すると、同じ作業領域を再利用できる。

### ポートの選択と旧 API からの移行

| 用途 | 構築例 |
|---|---|
| ホストの既定容量（256枠、最大256バケット） | `db.with_waiters(HostWait::new())` |
| ホストで1,024枠を確保 | `db.with_waiters(HostWait::with_capacity(1024)?)` |
| 256枠で読取先を最大64バケットに分類 | `db.with_waiters(HostWait::with_reader_budget(256, 64)?)` |
| 64枠の全員通知 | `db.with_waiters(HostWait::with_reader_budget(64, 0)?)` |
| タイマーやイベントループからポートを借用 | `db.try_with_waiters(&port)?` |
| 旧 `HostWait::<8>::new()` と同じ枠数を型で指定 | `db.with_waiters::<8, _>(effect_stm::host::HostWaitPort::<8>::new())` |

`HostWait` は実行時に容量を決める型になった。以前の `HostWait<Q>` は
`HostWaitPort<Q>` に置き換えられる。型に枠数が必要なければ `with_waiters` の型引数も省く。
ホストは構築時に起床先と登録表をまとめて用意する。`HostWait::new()` は確保に失敗すると panic する。
確保失敗を扱うには `HostWait::with_capacity` または `with_reader_budget` を使う。
容量ゼロ、サイズ計算の桁あふれ、確保失敗は
`effect_stm::WaitInitError` の `ZeroCapacity`、`Overflow`、`Allocation` で区別できる。

同じ起床先には一度に一つのストアだけを接続する。構成の誤りや二重接続を
エラーとして扱う場合は `try_with_waiters` を使う。静的容量の不一致、領域長の不一致、
接続中のポートはそれぞれ `CapacityMismatch`、`StorageMismatch`、`AlreadyAttached` となる。
失敗時も渡したストアとポートを消費する。借用して渡したポートの所有権は呼出し側に残る。
`with_waiters` はこれらの構築エラーで panic する。

外部の `WaitPort<Q>` には `storage(&self) -> effect_stm::spi::WaitStorageRef<'_>` を追加する。
静的な実装では、ポートに `effect_stm::spi::WaitStorage<M, WORDS>` を保持し、
`storage` からそのフィールドの `as_ref()` を返す。M は `Q.div_ceil(32)`、
WORDS は M とブロック当たりの読取バケット数の積で、全員通知なら0でよい。
例えば65枠、64バケットには `WaitStorage<3, 192>` を使う。
ラッパーは `storage()` と `capacity()` を内側のポートに転送する。起床先の実数はポートが
保証する。例えば33枠と34枠は同じ2ブロックに収まるので、領域長だけでは区別できない。
旧ポートには二重接続を検出する
共有状態がないため、任意の借用ポートを自動的に変換するアダプタは提供しない。
実行時に容量を決める実装は `WaitPort<0>` で `capacity()` を実装し、常に同じ正の値を返す。
低水準の `WaitRegistry::new` は接続を検査するため `const fn` ではなくなった。
静的構成ではポートの領域を定数で用意し、起動時に登録表を接続する。

## どの更新で起きるか

たとえば、空のキュー A と B の長さをそれぞれ10人が読んで待っているとする。
全員が登録後の再確認を済ませ、読取先と書込先を列挙できるとする。
A への追加で書く**すべてのセル**のバケットが B 側の読取バケットと重ならなければ、
その追加で起きるのは A を読んだ10人だけである。B 側の再投入枠は残る。
長さのセル同士が別バケットでも、A の要素を書き込む先が B の長さと衝突すれば両群が起きる。
同じセルを読んだ人は全員がそのセルの更新の通知対象になる。引数名や別名は区別しない。

`db.wait_capacity()` は同じストアに同時に登録できる枠数 Q、`db.wait_buckets()` は構築時に選んだ
バケット数 H を返す。H が0なら全員通知となる。固定長版はセル数 N を覆う最小の2のべき乗を
上限256まで求め、ポートの読者領域に収まるまで半分にする。セル番号を H で割った余りを使うので、
H が N 以上なら直接対応する。H が小さい場合、例えば H=64 のセル0と64は同じバケットで、
片方への書込みでも余分な再実行が起こる。

- 1ブロックは32枠。ホストの `with_reader_budget(Q, h)` は各ブロックに h 個の32ビット語を予約する。
  `new()` と `with_capacity(Q)` は h=256 を使う。[測定例](../selective_wakeup_validation.md#ホストの既定値)では
  既定の256枠で22,624バイトを確保した。空きが多い場合も更新時に全ブロックを調べるので、
  同時待機数の上限が分かるときは必要な枠数を指定するとよい。
  h が2のべき乗でなくてもよい。例えば h=63 なら H は最大32になる。H が予約数を下回っても予約は残る。
  `port.reserved_bytes()` は起床先と登録表のヒープ領域を返し、ポート自身と Waker は含めない。
- 区画のあるストアは固定部だけに触れる取引も含めて H=0 とする。h=0 を指定すれば読者語の予約を省ける。
  低水準の `WaitRegistry::new(port)` も全員通知を使う。
- 外部方式は [AttemptLog](../../crates/stm-spi/src/attempt_log.rs) の件数だけでも待機できる。
  選択的に通知するには `access()` で生きたログを貸し出し、`AttemptAccess` で全セル番号を列挙する。
  H が正でも、読取先が1件でも不明な待機者は全更新を受け、書込先が1件でも不明な更新は全員に通知する。
  ログの一部を無視して通知対象を狭めることはない。

次の例ではセル0の更新を待つ。セル1を更新しても、待機者には最後の再投入が残る。
セル0への書込みが確定すると通常の `run` から通知される。
既定の [`ss-pair-ro`](../../crates/effect-stm/README.md#自動拡張待機版共有との併用) では、
`wait_for` のように1語を読み `check` する取引でも読取り専用の確定を使える。
固定長ストアでの選択通知は、版を共有していても実際に書き込んだセルから対象を決める。

```rust
use effect_stm::{Policy, WaitPolicy, WaitPoll, stm_module};
use effect_stm::backends::SsStm;
use effect_stm::host::HostWait;

stm_module! {
    pub mod flags {
        pub shared { ready: [u32; 2] = [0; 2] }
        pub transaction wait_for(i: u32) -> u32 {
            let value = read(ready[i]);
            check(value != 0);
            value
        }
        pub transaction signal(i: u32) -> u32 {
            write(ready[i], 1);
            i
        }
    }
}

fn main() {
    let db = flags::Stm::<SsStm>::new().unwrap().with_waiters(HostWait::new());
    assert_eq!(db.wait_buckets(), 2);
    let policy = Policy::max_attempts(1).unwrap();
    let wait = WaitPolicy::max_resubmissions(2);
    let mut reader = flags::Context::<SsStm>::new();
    let mut writer = flags::Context::<SsStm>::new();
    let call = flags::wait_for::bind(&db, 0).unwrap();
    let WaitPoll::Pending(pending) = call.poll(&mut reader, policy, wait) else {
        panic!("expected to wait for cell 0");
    };
    let mut signal = |i| flags::signal::bind(&db, i).unwrap().run(&mut writer, policy).result;
    assert_eq!(signal(1), Ok(1));
    assert_eq!(pending.registration().is_armed(), Ok(true));
    assert_eq!(pending.stats().resubmissions, 1);
    assert_eq!(signal(0), Ok(0));
    let WaitPoll::Ready(done) = pending.resume() else {
        panic!("expected a notification for cell 0");
    };
    assert_eq!(done.error, None);
    assert_eq!(done.last.unwrap().result, Ok(1));
    assert_eq!(done.stats.resubmissions, 2);
}
```

## 終了理由と上限

最初に `WaitReport.error` で待機機構のエラーを確認し、次に `last` の取引結果を確認する。
`error == None` でも、算術異常、競合上限、容量不足などで取引が失敗している場合がある。
`last` には最終要求の従来の報告が入る。受付停止で初回要求を開始できなかった場合だけ `None` になる。

| 待機終了理由 | 何が起きたか |
|---|---|
| `EmptyReadSet` | 本体で共有値を読まずに条件待ちを要求した。定数、自己書込の読戻し、区画表の開始時検査だけでは待てない |
| `WaiterFull` | 登録時に空き枠を取得できなかった |
| `ResubmissionLimit` | 再確認または次の再実行が上限を超えるため、休止せず終了した |
| `Maintenance` | 保守のため受付が閉じている |
| `Cancelled` / `TimedOut` | 明示解除またはポートの期限到来で終了した |

`Policy::max_attempts(A)` は開始失敗を含めた要求ごとの試行上限で、競合だけが同じ要求内で再試行される。
`WaitPolicy::max_resubmissions(B)` は初回要求を除く。上の例では、初回、登録直後の再確認、通知後の取出しの
順に3要求を使う。B が0なら初回だけ、1なら登録直後の再確認までである。最大試行数は
`wait.attempt_bound(policy)` で求められる。命令予算は各試行で初期化する。
`stats` の `attempts`、`conflicts`、`retries`、`resubmissions` はそれぞれ総試行、競合、
条件未成立、再投入の回数である。休止と起床は `suspensions` と `wakes` で確認する。
通知も終了理由もなく戻った回数だけを `spurious` に数える。期限切れや取消しによる復帰は含めない。
上限のない診断値が飽和すると `saturated` が立つ。

複数のセルが一致しても同じ登録への通知はまとめられる。バケットの衝突や再確認中の更新で
起きた場合も、再実行すれば1要求を使う。
通知のない再 poll は再投入を消費しない。更新した値が前と同じでも書込みがあれば通知する。
読取専用の成功、競合、中止、待機では通知しない。別の消費者が先に取得する場合があり、
個別の成功や公平性、待ち時間の上限は保証しない。

## 非同期の実行と解除

`.await` は取引の外に置く。取引中に任意の Rust コードを呼んだり、停止した試行を再開したりはできない。
`run_async` が返した Future は初回の poll で要求を開始する。登録に成功するとその場で再確認する。
再投入は1回の poll につき最大1回で、通知が残れば自分を起こして executor に戻る。
再 poll で最新の Waker に交換してから通知を調べる。確定すれば同じ poll で登録を外し結果を返す。
`Pending` 中の Future を破棄すると登録を外す。結果を受け取る場合は明示的な解除を使う。

次の例では、1枠を専用に使う消費者を解除する。
ここでは実行順を決めて手動で再 poll するので、通知を捨てる `Waker::noop()` を使う。
実際の executor ではそのタスクの Waker が必要になる。

```rust
use effect_stm::{Policy, WaitError, WaitPolicy, stm_module};
use effect_stm::backends::SsStm;
use effect_stm::host::HostWait;

stm_module! {
    pub mod jobs {
        pub shared { queue: Queue<u32, 8> }
        pub transaction take() -> u32 {
            check(queue.len() > 0);
            queue.pop_front()
        }
    }
}

fn main() {
    use core::{future::Future, pin::pin, task::{Context, Poll, Waker}};

    let port = HostWait::with_capacity(1).unwrap();
    let db = jobs::Stm::<SsStm>::new().unwrap().try_with_waiters(&port).unwrap();
    let mut cx = jobs::Context::<SsStm>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let wait = WaitPolicy::max_resubmissions(2);
    let mut task = pin!(async {
        let call = jobs::take::bind(&db).unwrap();
        call.run_async(&mut cx, policy, wait).await
    });
    let mut scheduler = Context::from_waker(Waker::noop());
    assert!(task.as_mut().poll(&mut scheduler).is_pending());
    let ticket = port.ticket(0).unwrap();
    assert!(ticket.cancel());
    let Poll::Ready(report) = task.as_mut().poll(&mut scheduler) else {
        panic!("expected cancellation");
    };
    assert_eq!(report.error, Some(WaitError::Cancelled));
    assert!(!ticket.timeout());
}
```

`HostWait` を借用で渡すと、登録中の枠から `WaitTicket` を取得できる。
複数タスクでは、例えばイベントループで `pending.registration().slot()` から登録中に取得し、
タイマーにはチケット自体を渡す。後で枠番号から引き直すと別のタスクを解除し得る。
チケットは再投入の間も同じ呼出しに対応し、解除後の再利用先には効かない。世代が `u64::MAX`
に達するとその枠のチケットの発行を停止する。更新通知は使い続けられる。
`cancel()` と `timeout()` は先に記録された理由が優先される。戻り値 `true` は理由の記録を示す。
進行中の取引の確定は取り消せないため、実行結果は成功になり得る。
イベントループでは `pending.cancel()` で直接報告を受け取ることもできる。

## スレッドを休止する場合

[ホストの例](../../crates/stm-conformance/examples/retry_wait.rs)を
`cargo +stable run --locked -p stm-conformance --example retry_wait` で実行できる。
`HostWait::new()` は期限を設けない。`HostWait::with_timeout(duration)` は登録時からの経過時間を
同期の休止時に確認する。通知のない起床や再登録で起点をリセットしない。取引の実行中には割り込まない。
非同期とイベントループの期限には外部タイマーから `ticket.timeout()` を使う。
`suspensions` と `wakes` は待機機構への引渡しと復帰を数える。休止直前に通知を確認して
OS のスレッド切替がなかった場合も数える。

ホストは枠ごとに mutex と条件変数を持つ。短い同期区間でも mutex の取得時に競合して
呼出し側が待たされることがあり、実時間の上限は保証しない。休止側のビット確認と休止への移行を、
起床側が同じ mutex を取得して通知する処理と同期させる。非同期の通知先を最初に設定するときと
交換するとき、ホストが `Arc<Waker>` を1個確保し、executor が Waker を複製する。
同じ起床先だと判定できれば再利用する。更新側では確保済みの Arc を複製し、mutex を解放してから
起床を依頼する。最後の Arc の破棄も更新側で起こり得る。executor の起床・破棄処理は
panic、ブロック、失敗し得る確保を伴わないものを使う。
`Send` はポートや借用する値などの型による。コアの Future 自体はヒープを使わない。

## 通知を取りこぼさない仕組み

1. 最上位の条件が未成立なら中止前に共有読取先を要約する。仮書込みやノードの確保・解放を破棄し、
   ロック、参加者枠、読者登録、区画表のガードを返す。待機中は試行を保持しない。
2. 枠と起床先を確保する。選択的起床では再確認中の印 `checking` を付けてから通知ビット `armed`
   を立てる。閉鎖と解除を確認し、前回の依存を外し、同じ入力で取引を先頭から実行する。
   登録前の更新は再確認で観測できる。通知後の再投入にも同じ枠と手順を使う。
3. 選択的起床で再確認後も待つ場合、試行の中止後に今回の読取先をすべて `readers` に登録し、
   最後に `checking` を外す。監視先が A から B に変わっても、この間はどの更新でも通知される。
   1件でも読取先が不明なら、その枠は `checking` を残したまま待つ。
   ここで `armed` を立て直すと再確認中の通知を失うため、消えていれば休止せず再投入する。
4. 更新者は確定直前に最終書込先を要約し、確定に成功して STM の資源を返した後だけ通知する。
   各ブロックで先に `checking`、次に書込先の `readers` を読み、その和集合の `armed` を落とす。
   H=0 または書込先が1件でも不明なら、ブロック内のすべての `armed` を落とす。
   自分がビットを落とした枠だけに配送する。休止直前の通知を保持するのはポートの役割である。
5. 待機終了時には通知ビットと依存、起床先、枠を順に解放する。以前の配送だけが遅れて届いても、
   新しい登録のビットは操作しない。通知対象の読取とビット消去の間に枠が再利用された場合は、
   この競合1回につき新しい待機者に余分な通知と再投入が1回生じ得る。起床先を取得した後にタスクが終了する場合も
   ポートが扱う。

登録表は32枠ずつのブロックで所有と通知のビットを管理し、受付停止は独立したフラグで管理する。
操作はすべて `SeqCst`。登録側は通知ビットを立てた後に受付を再確認する。停止側は先に受付を閉じ、
全ブロックを走査する。走査が済んだブロックで登録が進んでも、停止を見た呼出しは休止しない。
空き枠の探索は最大 Q 枠で打ち切る。並行して空いた枠を取り逃す場合もある。
`explicit-layout` の区画版で待機させる場合、所有者の型は `'static` を満たす必要がある。
ストアや作業領域の借用期間、ポートの借用期間にこの制約はない。明示レイアウトの領域名
`with_waiters`、`try_with_waiters`、`wait_capacity`、`wait_buckets`、`close_waiters`、`waiters_closed` は生成メソッド用に予約されている。

## 区画の追加と保守

[区画の自動拡張](growth.md#ホストでの拡張と回復)と条件待ちは別々に選ぶ。
`#[growable]` のワーカーは `wait()` と `wait_async()` でも、登録を外してから区画を追加する。
拡張前の条件の再確認も同じ64回の上限に含める。区画の追加後に再び条件を待つ場合は新しい登録になる。
個別に `bind` した取引の `run_wait` と `run_async` は区画を追加しない。区画不足なら最終要求の不足情報に従って回復する。
`run_with_growth` は通常の `run` を使うので条件未成立で待機しない。
区画版の待機対応ストアでは、手動と自動のどちらでも更新を確定した利用者取引、区画の予約・公開・取消し、
末尾の論理的な切離しが全員に通知する。予約不要の確認、確保だけの処理、物理的な回収だけでは通知しない。
待機者は再実行時に所属と世代も読み直す。古い参照の誤りは通常の参照エラーとして扱う。

1. [保守手順](advanced/rebase.md#停止から再開まで)に従い、まず `db.close_waiters()` で受付を閉じる。
   既に受付済みの要求は完了し得る。待機者を実行して `Maintenance` で終了させるか、
   待機ハンドルや Future を破棄する。閉鎖中の新しい待機要求は初回試行なしで `Maintenance` になる。
   `run` と `run_metered` は0試行で `WouldBlock` を返す。管理要求は `GrowthError::InProgress`
   で拒否される場合がある。管理処理の権利を失わず、必要なら退避させる。
2. 通知者、実行中の試行、待機者を合流させ、借用を解消する。対応する6方式で所有者が
   `db.rebase()` を実行する。失敗したら閉鎖は続く。`db.waiters_closed()` で確認できる。
   登録ハンドルを `mem::forget` で失うと `RebaseError::Registered` になり、再開できない。
3. 成功時に内部の受付が開く。再共有する前に `db.resume_growth()` で退避した権利を回収し、
   公開または取消しを終える。ハンドルを取り直し、再び束縛する。
   Global Lock では rebase は不要で、閉鎖は終了時にのみ使う。

## ベアメタルと Awkernel

[ポート契約](../../crates/stm-spi/src/wait.rs)では、各ストアの枠と起床先の対応を専用に保ち、
通知後に更新者とスケジューラが進行することを前提とする。休止可能な実行状態かどうかはポートで検査する。
ISR、外側を含む IRQ 禁止中、進行に必要なロックの保持中に休止しない。ISR は外部イベントだけを通知する。

- [ベアメタル例](../../ports/baremetal/README.md#1枠の待機と割り込み通知)では、待機中の消費者が制御を返し、
  同じコアの生産者を動かす。空き待ちのスピンは行わない。
- [Awkernel 用アダプタ](../../ports/awkernel/README.md#非同期タスクの待機)はタスクの Waker を
  固定長の枠に保存し、通知をタスク側に渡す。割込み制御やスケジューラへの接続は移植先が担当する。

[選択的起床の検証と測定](../selective_wakeup_validation.md)に試験範囲、資源と処理量、未検証の環境をまとめた。
初版の全員通知については[従来の検証記録](../retry_validation.md)を参照。
