//! Exercise real executor wakeups as well as a forced, typed handoff.
#![forbid(unsafe_code)]
#[path = "support/backends.rs"]
mod backends;
use effect_stm::{
    AttemptLog, BranchWrites, Error, WaitError, WaitPolicy,
    delegation::{AsyncConfigError, AsyncError, AsyncRuntime, Role},
    dispatch::SharedError,
    host::HostWait,
    prelude::*,
};
use std::{
    future::{poll_fn, ready},
    pin::pin,
    sync::{Arc, atomic::Ordering::SeqCst},
    task::Poll,
};
use stm_backends::GlobalLock;
use tokio::time::timeout;

const WAIT: WaitPolicy = WaitPolicy::max_resubmissions(2);
#[path = "../../../verification/async_delegation/script.rs"]
mod script;
use script::{LIMIT, OPEN, RELEASE, Script};

stm_module! {
    pub mod jobs {
        pub shared { urgent: Queue<u32, 8>, normal: Queue<u32, 8>, marker: u32 = 0 }
        pub transaction take() -> u32 {
            or_else({
                if urgent.len() == 0 { retry(); }
                urgent.pop_front()
            }, {
                if normal.len() == 0 { retry(); }
                normal.pop_front()
            })
        }
        pub transaction put(high: bool, low: bool) -> u32 {
            if high { urgent.push_back(42); }
            if low { normal.push_back(17); }
            urgent.len() + normal.len()
        }
        pub transaction touch() -> u32 { write(marker, read(marker) + 1); read(marker) }
        pub transaction guarded_touch() -> u32 {
            let n = read(marker);
            check(n > 0);
            write(marker, n + 1);
            n + 1
        }
        pub transaction constant() -> u32 { check(false); 0 }
        pub transaction observe() -> u32 { read(marker) }
    }
}

type Tx<'a, B> =
    <B as Backend>::Tx<'a, { jobs::CELLS }, { jobs::READ_BOUND }, { jobs::WRITE_BOUND }>;

async fn queues<B: Backend>()
where
    for<'a> Tx<'a, B>: AttemptLog + BranchWrites,
{
    let db = jobs::Stm::<B>::new()
        .unwrap()
        .with_waiters(HostWait::with_capacity(1).unwrap());
    let rt = Arc::new(
        AsyncRuntime::builder(db)
            .max_attempts(8)
            .max_delegates(2)
            .build()
            .unwrap(),
    );
    for (high, low) in [(true, false), (false, true), (true, true)] {
        let reader = rt.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut worker = reader.worker().unwrap();
            let mut take = pin!(worker.run_async(jobs::take::bind(reader.store()).unwrap(), WAIT));
            tokio::select! {
                biased;
                _ = &mut take => panic!("both queues were empty"),
                _ = ready(()) => tx.send(()).unwrap(),
            }
            take.await.unwrap()
        });
        rx.await.unwrap();
        let mut worker = rt.worker().unwrap();
        let call = jobs::put::bind(rt.store(), high, low).unwrap();
        let (put, _) = worker.run_report_async(call).await.unwrap();
        assert_eq!(put.result, Ok(u32::from(high) + u32::from(low)));
        let report = timeout(LIMIT, task).await.unwrap().unwrap();
        assert_eq!(report.error, None);
        assert_eq!(report.stats.resubmissions, 2);
        assert_eq!(report.stats.retries, 2);
        assert_eq!(
            report.last.unwrap().0.result,
            Ok(if high { 42 } else { 17 })
        );
        if high && low {
            let call = jobs::take::bind(rt.store()).unwrap();
            let next = worker.run_async(call, WAIT).await.unwrap();
            assert_eq!(next.stats.resubmissions, 0);
            assert_eq!(next.last.unwrap().0.result, Ok(17));
        }
    }
    let weak = Arc::downgrade(&rt);
    let db = Arc::try_unwrap(rt).ok().unwrap().into_store();
    assert!(weak.upgrade().is_none());
    let state = db.into_values();
    assert!(state.urgent().eq([]) && state.normal().eq([]));
}

#[tokio::test]
async fn single_thread_progress_and_owned_store_recovery() {
    backends::for_backends!(fixed B => queues::<B>().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moving_tasks_and_worker_recovery_after_abort() {
    queues::<SsStm>().await;
    let db = jobs::Stm::<SsStm>::new()
        .unwrap()
        .with_waiters(HostWait::with_capacity(1).unwrap());
    let rt = Arc::new(
        AsyncRuntime::builder(db)
            .max_attempts(3)
            .max_delegates(1)
            .build()
            .unwrap(),
    );
    let reader = rt.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let mut worker = reader.worker().unwrap();
        let mut call = pin!(worker.run_async(jobs::take::bind(reader.store()).unwrap(), WAIT));
        tokio::select! {
            biased;
            _ = &mut call => panic!(),
            _ = ready(()) => tx.send(()).unwrap(),
        }
        call.await
    });
    rx.await.unwrap();
    assert!(rt.worker().unwrap().id().is_none());
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let mut worker = rt.worker().unwrap();
    assert_eq!(worker.id(), Some(0));
    let mut take = pin!(worker.run_async(jobs::take::bind(rt.store()).unwrap(), WAIT));
    tokio::select! {
        biased;
        _ = &mut take => panic!("the cancelled task leaked its registration"),
        _ = ready(()) => rt.store().close_waiters(),
    }
    assert_eq!(take.await.unwrap().error, Some(WaitError::Maintenance));
}

#[tokio::test]
async fn errors_do_not_consume_later_requests_or_conflate_wait_and_stm_failures() {
    let port = HostWait::with_capacity(1).unwrap();
    let other_port = HostWait::new();
    let new = || jobs::Stm::<SsStm>::new().unwrap();
    let db = new().with_waiters(&port);
    let replies = HostWait::with_capacity(1).unwrap();
    let bad = AsyncRuntime::builder(new())
        .max_attempts(3)
        .max_delegates(2)
        .reply_port(&replies)
        .build();
    assert!(matches!(
        bad,
        Err(AsyncConfigError::Port(stm::WaitInitError::CapacityMismatch))
    ));
    let rt = AsyncRuntime::builder(db)
        .max_attempts(3)
        .max_delegates(1)
        .reply_port(&replies)
        .build()
        .unwrap();
    let db = rt.store();
    let mut worker = rt.worker().unwrap();
    let other = new().with_waiters(&other_port);
    assert_eq!(
        worker
            .run_async(jobs::touch::bind(&other).unwrap(), WAIT)
            .await,
        Err(AsyncError::ForeignStore)
    );
    let take = || jobs::take::bind(db).unwrap();
    let (single, _) = worker.run_report_async(take()).await.unwrap();
    assert_eq!(single.result, Err(SharedError::Stm(Error::WouldBlock)));
    let constant = jobs::constant::bind(db).unwrap();
    assert_eq!(
        worker.run_async(constant, WAIT).await.unwrap().error,
        Some(WaitError::EmptyReadSet)
    );
    let short = worker
        .run_async(take(), WaitPolicy::max_resubmissions(1))
        .await
        .unwrap();
    assert_eq!(short.error, Some(WaitError::ResubmissionLimit));
    assert_eq!(short.stats.attempts, 2);
    for reason in [WaitError::Cancelled, WaitError::TimedOut] {
        let mut f = pin!(worker.run_async(take(), WAIT));
        tokio::select! {
            biased;
            _ = &mut f => panic!(),
            _ = ready(()) => {}
        }
        let mut peer = rt.worker().unwrap();
        assert_eq!(
            peer.run_async(take(), WAIT).await.unwrap().error,
            Some(WaitError::WaiterFull)
        );
        let ticket = port.ticket(0).unwrap();
        assert!(if reason == WaitError::Cancelled {
            ticket.cancel()
        } else {
            ticket.timeout()
        });
        assert_eq!(f.await.unwrap().error, Some(reason));
        assert!(port.ticket(0).is_none());
    }
}

#[derive(Clone, Copy)]
enum Scenario {
    Retry,
    Close,
    Abandon,
    Receive,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delegated_reply_wait_recovery_and_maintenance() {
    use Scenario::*;
    for scenario in [Retry, Close, Abandon, Receive] {
        handoff::<Script>(scenario).await;
        handoff::<Script<SsStm>>(scenario).await;
    }
}

async fn handoff<B: Backend>(scenario: Scenario)
where
    for<'a> Tx<'a, B>: AttemptLog + BranchWrites,
{
    OPEN.store(false, SeqCst);
    RELEASE.store(false, SeqCst);
    let port = HostWait::with_capacity(1).unwrap();
    let db = jobs::Stm::<B>::new().unwrap().with_waiters(port);
    let rt = Arc::new(
        AsyncRuntime::builder(db)
            .max_attempts(8)
            .max_delegates(2)
            .build()
            .unwrap(),
    );
    macro_rules! prime {
        ($worker:ident,$rt:ident) => {{
            for _ in 0..32 {
                let call = jobs::observe::bind($rt.store()).unwrap();
                let _ = $worker.run_report_async(call).await.unwrap();
            }
            assert!($worker.delegation_enabled());
        }};
    }
    let mut member = rt.worker().unwrap();
    prime!(member, rt);
    let other = rt.clone();
    let leader = tokio::spawn(async move {
        let mut worker = other.worker().unwrap();
        prime!(worker, other);
        worker
            .run_report_async(jobs::touch::bind(other.store()).unwrap())
            .await
            .unwrap()
    });
    timeout(LIMIT, async {
        while !OPEN.load(SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    if matches!(scenario, Scenario::Abandon | Scenario::Receive) {
        // The member's one-word update must observe the leader's commit.
        let call = jobs::guarded_touch::bind(rt.store()).unwrap();
        let mut future = Box::pin(member.run_report_async(call));
        tokio::select! {
            biased;
            _ = &mut future => panic!("the leader is still paused"),
            _ = ready(()) => {}
        }
        if matches!(scenario, Scenario::Abandon) {
            drop(future);
            assert_eq!(member.id(), None);
            assert!(rt.worker().unwrap().id().is_none());
            let before = jobs::observe::bind(rt.store()).unwrap();
            assert_eq!(
                member.run_report_async(before).await.unwrap().0.result,
                Ok(0)
            );
            RELEASE.store(true, SeqCst);
        } else {
            RELEASE.store(true, SeqCst);
            let (report, role) = timeout(LIMIT, future).await.unwrap().unwrap();
            assert!(matches!(role, Role::Member(_)));
            assert_eq!((report.attempts, report.conflicts), (2, 1));
            assert_eq!(report.result, Ok(2));
        }
        let (own, role) = timeout(LIMIT, leader).await.unwrap().unwrap();
        assert_eq!(own.result, Ok(1));
        assert!(matches!(role, Role::Leader(_)));
        let after = jobs::observe::bind(rt.store()).unwrap();
        assert_eq!(
            member.run_report_async(after).await.unwrap().0.result,
            Ok(2)
        );
        assert!(member.id().is_some());
        return;
    }
    let mut f = pin!(member.run_async(jobs::take::bind(rt.store()).unwrap(), WAIT));
    poll_fn(|cx| {
        assert!(f.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    if matches!(scenario, Scenario::Close) {
        rt.store().close_waiters();
    }
    RELEASE.store(true, SeqCst);
    let (own, role) = timeout(LIMIT, leader).await.unwrap().unwrap();
    assert_eq!(own.result, Ok(1));
    assert!(matches!(role, Role::Leader(_)));
    if matches!(scenario, Scenario::Close) {
        let report = timeout(LIMIT, f).await.unwrap().unwrap();
        assert_eq!(report.error, Some(WaitError::Maintenance));
        assert_eq!((report.stats.attempts, report.stats.conflicts), (1, 1));
        assert!(matches!(report.last.unwrap().1, Role::Member(_)));
        return;
    }
    // Poll once more to receive the member reply and complete registration.
    tokio::select! {
        biased;
        _ = &mut f => panic!("no item yet"),
        _ = ready(()) => {}
    }
    let mut writer = rt.worker().unwrap();
    for _ in 0..8 {
        let _ = writer
            .run_report_async(jobs::observe::bind(rt.store()).unwrap())
            .await
            .unwrap();
    }
    let put = jobs::put::bind(rt.store(), false, true).unwrap();
    assert_eq!(writer.run_report_async(put).await.unwrap().0.result, Ok(1));
    let report = timeout(LIMIT, f).await.unwrap().unwrap();
    assert_eq!(report.error, None);
    assert_eq!((report.stats.attempts, report.stats.conflicts), (4, 1));
    assert_eq!(report.last.unwrap().0.result, Ok(17));
}

#[tokio::test]
async fn direct_sync_and_async_reports_match_across_success_and_rollback() {
    backends::for_backends!(fixed B => compare::<B>().await);
}

async fn compare<B: Backend>()
where
    for<'a> Tx<'a, B>: AttemptLog + BranchWrites,
{
    let fresh = || {
        jobs::Stm::<B>::new()
            .unwrap()
            .with_waiters(HostWait::with_capacity(1).unwrap())
    };
    let policy = Policy::max_attempts(3).unwrap();
    let direct = fresh();
    let synced = fresh();
    let rt = AsyncRuntime::builder(fresh())
        .max_attempts(3)
        .max_delegates(2)
        .build()
        .unwrap();
    {
        let mut cx = jobs::Context::<B>::new();
        let sync = effect_stm::delegation::Runtime::builder(&synced)
            .max_attempts(3)
            .build()
            .unwrap();
        let mut issuer = sync.worker().unwrap();
        let mut worker = rt.worker().unwrap();
        macro_rules! compare_call {
            ($name:ident $(,$arg:expr)*) => {{
                let expected = jobs::$name::bind(&direct,$($arg),*).unwrap().run(&mut cx,policy).into_dispatch();
                let a = issuer.run_report(jobs::$name::bind(&synced,$($arg),*).unwrap()).unwrap();
                let b = worker.run_report_async(jobs::$name::bind(rt.store(),$($arg),*).unwrap()).await.unwrap();
                assert_eq!(a,b);
                assert_eq!(a,(expected,Role::Solo));
            }};
        }
        compare_call!(take);
        for _ in 0..8 {
            compare_call!(put, false, true);
        }
        // The first insertion must roll back when the second queue is full.
        compare_call!(put, true, true);
        compare_call!(take);
        compare_call!(put, true, false);
        compare_call!(take);
        compare_call!(touch);
    }
    for db in [direct, synced, rt.into_store()] {
        let values = db.into_values();
        assert_eq!(values.marker, 1);
        assert!(values.urgent().eq([]));
        assert!(values.normal().eq([17; 7]));
    }
}
