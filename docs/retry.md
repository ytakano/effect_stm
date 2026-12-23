# 条件が成立するまで待つ取引

空のキューから仕事を取り出したい場合は、`pop_front()` の前に `retry()` を呼ぶ条件を書く。
ガードのない `pop_front()` は空なら `Empty` で終わる。満杯のときに生産者を待たせるには
`push_back` の前に `check(queue.len() < 8)` を置く。条件が偽なら `retry()` と同じ動作になる。
複数のキューを優先順に調べるときは [`or_else`](or_else.md) を使う。
左の条件未成立で右へ進んでも、待機登録や再投入は発生しない。両方が空なら取引の先頭から
両枝で読んだ共有セルに依存して待ち、通知後は左から選び直す。

## 1枠のイベントループ

[最小構成](shared.md#最小構成)にホスト用の `stm-host = { path = "../crates/stm-host" }` を加える。
このページの Rust 例はそれぞれ単独の `src/main.rs` として実行できる。
この例はタスクを一つずつ実行し、消費者が待っている間に生産者の通常の `run` を進める。

```rust
use stm::{Policy, WaitPolicy, stm_module};
use stm_backends::Tl2;
use stm_host::HostWait;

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
    use stm::WaitPoll;

    let db = jobs::Stm::<Tl2>::new().unwrap().with_waiters::<1, _>(HostWait::new());
    let mut consumer = jobs::Context::<Tl2>::new();
    let mut producer = jobs::Context::<Tl2>::new();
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
| `run(&mut cx, policy)` | 従来の報告。条件未成立は `WouldBlock`。待機登録はせず、待機対応ストアで更新を確定すれば全員に通知する |
| `poll(&mut cx, policy, wait)` | `WaitPoll::Ready(report)` または `Pending(handle)`。一度イベントループへ戻り、起床時に `handle.resume()` する |
| `run_wait(&mut cx, policy, wait)` | `ParkPort` が休止と起床を担当する。呼出しスレッドを休止してよい場合に使う |
| `run_async(&mut cx, policy, wait).await` | `WakerPort` が現在のタスクの Waker を保管する。初回 poll から実行し、待機中は executor に制御を返す |

既定のストアに待機領域はない。ストア構築後、共有やハンドルの取得より前に
`with_waiters::<Q, _>(port)` で1～31枠を選ぶ。ポートの起床先は登録表ごとに専用にする。
共有状態 DSL と `pub store` では `bind` を使う。`explicit-layout` のハンドルを使う取引では
既定ストアに `bind`、待機対応ストアに `bind_wait` を使う。後者でも通常の `run` を使える。
作業領域は待機中もその呼出しが借用する。別の仕事には別の `Context` を使う。
待機ハンドルを消費するか Future を破棄すると、同じ作業領域を再利用できる。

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

通知はストア単位でまとめられる。別の条件の更新で起きても再実行すれば1要求を使う。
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
use stm::{Policy, WaitError, WaitPolicy, stm_module};
use stm_backends::Tl2;
use stm_host::HostWait;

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

    let port = HostWait::new();
    let db = jobs::Stm::<Tl2>::new().unwrap().with_waiters::<1, _>(&port);
    let mut cx = jobs::Context::<Tl2>::new();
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

[ホストの例](../crates/stm-conformance/examples/retry_wait.rs)を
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

1. 条件が未成立なら本体が共有値を読んだかを控えて試行を中止する。仮書込みやノードの確保・解放を破棄し、
   ロック、参加者枠、読者登録、区画表のガードを返す。待機中は試行を保持しない。
2. 空き枠に起床先を設定してから通知ビットを立て、同じ入力で取引を最初から実行する。
   登録前に更新された場合も、この再確認で公開後の値を読める。成功したらこの結果を返す。
3. 更新者は書込みを確定して STM の資源を返した後、通知ビットをまとめて落とし、対象を全員起こす。
   再確認中の通知でも、ビットが落ちていれば新たな通知を待たずに再実行できる。
   ビット確認から休止までの通知を保持するのはポートの役割である。
4. 待機終了時にはビット、起床先、枠を順に解放する。前の通知が遅れて届いてもビットは再び落とさない。
   起床先を同期下で取得してから呼ぶまでの間に対象のタスクが終了する可能性をポートで扱う。

コアは `WaitRegistry<P, Q>` ごとに `SeqCst` の `AtomicU32` を2個使う。
通知世代の一致に頼らず、空き枠の探索は最大 Q 枠で打ち切る。並行して空いた枠を取り逃す場合もある。
既存のバックエンドを直接拡張する場合は [AttemptLog](../crates/stm-spi/src/attempt_log.rs) が必要になる。
`explicit-layout` の区画版で待機させる場合、所有者の型は `'static` を満たす必要がある。
ストアや作業領域の借用期間、ポートの借用期間にこの制約はない。明示レイアウトの領域名
`with_waiters`、`close_waiters`、`waiters_closed` は生成メソッド用に予約されている。

## 区画の追加と保守

[区画の自動拡張](shared.md#ホストでの拡張と回復)と条件待ちは別々に選ぶ。
待機 API は区画を追加しない。区画不足なら最終要求の不足情報に従って回復する。
`run_with_growth` は通常の `run` を使うので条件未成立で待機しない。
待機対応ストアでは、手動と自動のどちらでも更新を確定した利用者取引、区画の予約・公開・取消し、
末尾の論理的な切離しが全員に通知する。予約不要の確認、確保だけの処理、物理的な回収だけでは通知しない。
待機者は再実行時に所属と世代も読み直す。古い参照の誤りは通常の参照エラーとして扱う。

1. [保守手順](rebase.md#停止から再開まで)に従い、まず `db.close_waiters()` で受付を閉じる。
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

[ポート契約](../crates/stm-spi/src/wait.rs)では、各ストアの枠と起床先の対応を専用に保ち、
通知後に更新者とスケジューラが進行することを前提とする。休止可能な実行状態かどうかはポートで検査する。
ISR、外側を含む IRQ 禁止中、進行に必要なロックの保持中に休止しない。ISR は外部イベントだけを通知する。

- [ベアメタル例](../ports/baremetal/README.md#1枠の待機と割り込み通知)では、待機中の消費者が制御を返し、
  同じコアの生産者を動かす。空き待ちのスピンは行わない。
- [Awkernel 用アダプタ](../ports/awkernel/README.md#非同期タスクの待機)はタスクの Waker を
  固定長の枠に保存し、通知をタスク側に渡す。割込み制御やスケジューラへの接続は移植先が担当する。

[検証結果と測定条件](retry_validation.md)に試験範囲、資源と処理量、未検証の環境をまとめた。
