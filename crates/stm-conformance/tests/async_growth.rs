//! Issuer-side growth, independent condition limits, and recovery rights.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;

use std::{
    pin::{Pin, pin},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    task::{Context, Poll, Wake},
};
use stm::{
    Error, Policy, WaitError, WaitPolicy,
    dispatch::{GrowableError, SharedError},
    segmented::AsyncGrowthStore,
};
use stm_backends::{SsStm, model};
use stm_delegation::{AsyncGrowthStatus, AsyncRuntime, Role};
use stm_host::{GrowthError, GrowthPolicy, GrowthStatus, Host, HostWaitPort, Manager, Resumed};

stm::stm_module! {
    pub mod journal {
        pub shared {
            phase: u32 = 0,
            count: u32 = 0,
            #[growable]
            items: List<u32, 65>,
        }
        pub transaction append(value: u32, wait: bool, fail: bool) -> u32 {
            write(count, read(count) + 1);
            if wait { check(read(phase) >= 1); }
            items.push_back(value);
            if fail { abort(17); }
            if wait { check(read(phase) >= 2); }
            read(count)
        }
        pub transaction advance(next: u32) -> u32 {
            write(phase, next);
            read(count)
        }
    }
}

const GROW: GrowthPolicy = GrowthPolicy {
    max_additions: 1,
    max_resubmissions: 1,
};
const NOW: WaitPolicy = WaitPolicy::max_resubmissions(0);

fn policy() -> Policy {
    Policy::max_attempts(8).unwrap()
}

#[derive(Default)]
struct Signal(AtomicBool);
impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.0.store(true, SeqCst);
    }
}

// Drive only explicitly scheduled polls. A condition wait must remain pending
// until a peer notifies it, even if the worker yields between requests.
fn drive<F: Future>(mut task: Pin<&mut F>, signal: &Arc<Signal>) -> Poll<F::Output> {
    let waker = signal.clone().into();
    for _ in 0..16 {
        signal.0.store(false, SeqCst);
        let poll = task.as_mut().poll(&mut Context::from_waker(&waker));
        if poll.is_ready() || !signal.0.load(SeqCst) {
            return poll;
        }
    }
    panic!("unbounded self-wake")
}

fn ready<F: Future>(task: F) -> F::Output {
    let Poll::Ready(result) = drive(pin!(task), &Arc::default()) else {
        panic!("unexpected wait")
    };
    result
}

macro_rules! store {
    ($backend:ty, $port:expr) => {{
        let builder = journal::Stm::<$backend>::hosted(Host);
        let budget = builder.maximum_bytes().unwrap();
        builder
            .budget(budget)
            .new()
            .unwrap()
            .with_waiters::<1, _>($port)
    }};
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawned_workers_cross_a_segment_boundary_on_every_backend() {
    backends::for_backends!(segmented B => {
        let db = store!(B, HostWaitPort::new());
        let rt = AsyncRuntime::builder(db).max_attempts(8).build().unwrap();
        tokio::spawn(async move {
            let mut manager = Manager::<B>::new(policy()).unwrap();
            let mut worker = rt.worker().unwrap();
            for value in 1..=65 {
                let call = journal::append::bind(rt.store(), value, false, false).unwrap();
                let run = worker
                    .run_with_growth_async(call, &mut manager, GROW, NOW)
                    .await
                    .unwrap();
                let added = u32::from(value == 1 || value == 65);
                assert!(matches!(run.status, AsyncGrowthStatus::Complete));
                assert_eq!((run.additions, run.resubmissions), (added, added));
                assert_eq!(run.user.error, None);
                assert_eq!(run.user.stats.resubmissions, 0);
                assert_eq!(run.user.last.unwrap().0.result, Ok(value));
                let user = run.user_counts;
                let management = run.management_counts;
                assert_eq!(user.attempts - user.conflicts, u128::from(added) + 1);
                assert_eq!(
                    management.attempts - management.conflicts,
                    2 * u128::from(added)
                );
            }
            drop(worker);
            let values = rt.into_store().into_values().unwrap();
            assert_eq!(values.count, 65);
            assert!(values.items().eq(1..=65));
        })
        .await
        .unwrap();
    });
}

mod handoff {
    use super::model;
    use std::{cell::Cell, sync::mpsc, time::Duration};

    // Pause a lock acquisition or a read of the locked version. The observer must
    // remain infallible, including when an assertion releases the controller.
    pub(super) const TIMEOUT: Duration = Duration::from_secs(10);
    pub(super) struct Pause {
        skip: usize,
        stopped: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
    }
    thread_local! {
        pub(super) static PAUSE: Cell<Option<Pause>> = const { Cell::new(None) };
    }
    pub(super) struct Gate;
    impl model::Observer for Gate {
        fn step(step: model::Step) {
            if matches!(
                step,
                model::Step::Cas(_) | model::Step::Cas64(_) | model::Step::Load64(1)
            ) && let Some(mut pause) = PAUSE.take()
            {
                if pause.skip > 0 {
                    pause.skip -= 1;
                    PAUSE.set(Some(pause));
                } else {
                    let _ = pause.stopped.send(());
                    let _ = pause.resume.recv_timeout(TIMEOUT);
                }
            }
        }
    }
    pub(super) fn gate(skip: usize) -> (Pause, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (stopped, waiting) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        (
            Pause {
                skip,
                stopped,
                resume,
            },
            waiting,
            release,
        )
    }
}

#[test]
fn member_manages_the_shortage_only_after_receiving_the_leaders_reply() {
    use handoff::*;
    use std::thread;
    type B = model::Global<Gate>;
    let db = store!(B, HostWaitPort::new());
    let rt = AsyncRuntime::builder(db)
        .max_attempts(2)
        .max_delegates(2)
        .build()
        .unwrap();
    thread::scope(|scope| {
        let db = rt.store();
        let append = move |value| journal::append::bind(db, value, false, false).unwrap();
        let (hold, locked, unlock) = gate(0);
        let holder = scope.spawn(move || {
            PAUSE.set(Some(hold));
            let report = append(1).run(&mut journal::Context::<B>::new(), policy());
            assert_eq!(report.result, Err(stm::containers::Failure::PoolExhausted));
        });
        locked.recv_timeout(TIMEOUT).unwrap();
        let mut leader = rt.worker().unwrap();
        let mut member = rt.worker().unwrap();
        for worker in [&mut leader, &mut member] {
            for _ in 0..32 {
                let (report, _) = ready(worker.run_report_async(append(1))).unwrap();
                assert_eq!((report.attempts, report.conflicts), (2, 2));
            }
            assert!(worker.delegation_enabled());
        }
        // The failed first CAS elects the leader. Stop after its second
        // failed CAS while the lane still accepts the member's request.
        let (pause, elected, release) = gate(1);
        let leader = scope.spawn(move || {
            PAUSE.set(Some(pause));
            let (report, role) = ready(leader.run_report_async(append(2))).unwrap();
            assert!(matches!(role, Role::Leader(_)));
            assert_eq!((report.attempts, report.conflicts), (2, 2));
        });
        elected.recv_timeout(TIMEOUT).unwrap();
        let mut manager = Manager::<B>::new(policy()).unwrap();
        let mut task = pin!(member.run_with_growth_async(append(3), &mut manager, GROW, NOW));
        let signal = Arc::default();
        assert!(drive(task.as_mut(), &signal).is_pending());
        unlock.send(()).unwrap();
        holder.join().unwrap();
        release.send(()).unwrap();
        leader.join().unwrap();
        assert!(signal.0.load(SeqCst));
        assert_eq!(db.management().storage_info().unwrap().published, 0);
        let Poll::Ready(Ok(run)) = drive(task.as_mut(), &signal) else {
            panic!("expected the member to finish growth")
        };
        assert!(matches!(run.status, AsyncGrowthStatus::Complete));
        assert_eq!((run.additions, run.resubmissions), (1, 1));
        assert_eq!(
            (run.user_counts.attempts, run.user_counts.conflicts),
            (3, 1)
        );
        assert_eq!(run.management_counts.attempts, 2);
        assert_eq!(run.user.last.unwrap().0.result, Ok(1));
    });
    let values = rt.into_store().into_values().unwrap();
    assert_eq!(values.count, 1);
    assert!(values.items().eq([3]));
}

#[test]
fn limits_preserve_shortage_and_reject_foreign_management_without_an_attempt() {
    let db = store!(SsStm, HostWaitPort::new());
    let other = store!(SsStm, HostWaitPort::new());
    let rt = AsyncRuntime::builder(db).max_attempts(8).build().unwrap();
    let mut worker = rt.worker().unwrap();
    let mut manager = Manager::<SsStm>::new(policy()).unwrap();
    let append = || journal::append::bind(rt.store(), 42, false, false).unwrap();
    let limited =
        ready(worker.run_with_growth_async(append(), &mut manager, GrowthPolicy::default(), NOW))
            .unwrap();
    assert!(matches!(
        limited.status,
        AsyncGrowthStatus::ResubmissionLimit
    ));
    assert_eq!((limited.additions, limited.resubmissions), (0, 0));
    assert_eq!(
        (
            limited.user_counts.attempts,
            limited.management_counts.attempts
        ),
        (1, 0)
    );
    let Err(GrowableError::PoolExhausted(shortage)) = limited.user.last.unwrap().0.result else {
        panic!("lost shortage")
    };
    let foreign = other.grow_once(shortage, &mut manager, true);
    assert!(matches!(
        foreign.result,
        Err(GrowthStatus::Reserve(GrowthError::ForeignStore))
    ));
    assert_eq!(foreign.attempts, 0);
    assert_eq!(other.management().storage_info().unwrap().published, 0);

    let no_add = GrowthPolicy {
        max_additions: 0,
        ..GROW
    };
    let stopped = ready(worker.run_with_growth_async(append(), &mut manager, no_add, NOW)).unwrap();
    assert!(matches!(
        stopped.status,
        AsyncGrowthStatus::Failure(GrowthStatus::AdditionLimit)
    ));
    assert_eq!((stopped.additions, stopped.resubmissions), (0, 0));
    assert_eq!(stopped.management_counts.attempts, 1);
    assert_eq!(rt.store().management().storage_info().unwrap().published, 0);

    let run = ready(worker.run_with_growth_async(append(), &mut manager, GROW, NOW)).unwrap();
    assert!(matches!(run.status, AsyncGrowthStatus::Complete));
    assert_eq!((run.additions, run.resubmissions), (1, 1));
    assert_eq!(run.user.last.unwrap().0.result, Ok(1));
    assert_eq!(
        (run.user_counts.attempts, run.management_counts.attempts),
        (2, 2)
    );
    // The previous shortage is now stale. A recheck can succeed even when
    // physical additions are forbidden.
    let step = rt.store().grow_once(shortage, &mut manager, false);
    assert!(matches!(step.result, Ok(false)));
    assert_eq!((step.attempts, step.conflicts), (1, 0));
    assert_eq!(rt.store().management().storage_info().unwrap().published, 1);
}

#[test]
fn condition_budget_spans_both_sides_of_growth_without_counting_growth_as_a_wait() {
    for limit in [2, 4] {
        let port = HostWaitPort::new();
        let db = store!(SsStm, &port);
        let rt = AsyncRuntime::builder(db).max_attempts(8).build().unwrap();
        let mut manager = Manager::<SsStm>::new(policy()).unwrap();
        {
            let mut worker = rt.worker().unwrap();
            let db = rt.store();
            let mut cx = journal::Context::<SsStm>::new();
            let mut task = pin!(worker.run_with_growth_async(
                journal::append::bind(db, 42, true, false).unwrap(),
                &mut manager,
                GROW,
                WaitPolicy::max_resubmissions(limit),
            ));
            let signal = Arc::default();
            assert!(drive(task.as_mut(), &signal).is_pending());
            assert!(port.ticket(0).is_some());
            assert_eq!(db.management().storage_info().unwrap().published, 0);
            let mut advance = |next| {
                let call = journal::advance::bind(db, next).unwrap();
                assert_eq!(call.run(&mut cx, policy()).result, Ok(0));
                assert!(signal.0.load(SeqCst));
            };
            advance(1);
            if limit == 4 {
                assert!(drive(task.as_mut(), &signal).is_pending());
                assert!(port.ticket(0).is_some());
                assert_eq!(db.management().storage_info().unwrap().published, 1);
                advance(2);
            }
            let Poll::Ready(Ok(run)) = drive(task.as_mut(), &signal) else {
                panic!("expected a terminal wait result")
            };
            assert!(matches!(run.status, AsyncGrowthStatus::Complete));
            assert_eq!((run.additions, run.resubmissions), (1, 1));
            assert_eq!(run.management_counts.attempts, 2);
            assert_eq!(run.user.stats.resubmissions, limit);
            assert_eq!(run.user_counts.attempts, u128::from(limit) + 2);
            assert!(port.ticket(0).is_none());
            if limit == 4 {
                assert_eq!(run.user.error, None);
                assert_eq!(run.user.last.unwrap().0.result, Ok(1));
            } else {
                assert_eq!(run.user.error, Some(WaitError::ResubmissionLimit));
            }
        }
        let values = rt.into_store().into_values().unwrap();
        assert_eq!(values.count, u32::from(limit == 4));
        assert!(values.items().eq((limit == 4).then_some(42)));
    }
}

#[test]
fn dropping_before_resubmission_leaves_a_published_segment_and_no_user_write() {
    let port = HostWaitPort::new();
    let db = store!(SsStm, &port);
    let rt = AsyncRuntime::builder(db).max_attempts(8).build().unwrap();
    let mut manager = Manager::<SsStm>::new(policy()).unwrap();
    {
        let mut worker = rt.worker().unwrap();
        let db = rt.store();
        let append = |value| journal::append::bind(db, value, false, false).unwrap();
        {
            let mut task = pin!(worker.run_with_growth_async(append(7), &mut manager, GROW, NOW));
            let signal = Arc::new(Signal::default());
            let waker = signal.clone().into();
            assert!(
                task.as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_pending()
            );
            assert!(signal.0.load(SeqCst));
            assert!(port.ticket(0).is_none());
            assert_eq!(db.management().storage_info().unwrap().published, 1);
        }
        let run = ready(worker.run_with_growth_async(append(8), &mut manager, GROW, NOW)).unwrap();
        assert_eq!(run.user.last.unwrap().0.result, Ok(1));
        assert_eq!((run.additions, run.resubmissions), (0, 0));
        assert_eq!(run.management_counts.attempts, 0);
    }
    let values = rt.into_store().into_values().unwrap();
    assert_eq!(values.count, 1);
    assert!(values.items().eq([8]));
}

#[test]
fn management_notifies_waiters_even_when_the_user_request_aborts() {
    let port = HostWaitPort::new();
    let db = store!(SsStm, &port);
    let rt = AsyncRuntime::builder(db).max_attempts(8).build().unwrap();
    let mut manager = Manager::<SsStm>::new(policy()).unwrap();
    {
        let db = rt.store();
        let mut worker = rt.worker().unwrap();
        let mut cx = journal::Context::<SsStm>::new();
        let mut observer = pin!(
            journal::append::bind(db, 1, true, false)
                .unwrap()
                .run_async(&mut cx, policy(), WaitPolicy::max_resubmissions(3))
        );
        let signal = Arc::default();
        assert!(drive(observer.as_mut(), &signal).is_pending());
        let aborted = ready(worker.run_with_growth_async(
            journal::append::bind(db, 2, false, true).unwrap(),
            &mut manager,
            GROW,
            NOW,
        ))
        .unwrap();
        assert!(matches!(aborted.status, AsyncGrowthStatus::Complete));
        assert_eq!(
            aborted.user.last.unwrap().0.result,
            Err(GrowableError::Shared(SharedError::Stm(Error::Aborted(17))))
        );
        assert_eq!((aborted.additions, aborted.resubmissions), (1, 1));
        assert!(signal.0.load(SeqCst));
        assert!(drive(observer.as_mut(), &signal).is_pending());
    }
    assert!(port.ticket(0).is_none());
    let values = rt.into_store().into_values().unwrap();
    assert_eq!(values.count, 0);
    assert!(values.items().next().is_none());
}

#[test]
fn publication_failure_returns_the_prepared_segment_for_exclusive_recovery() {
    struct OneCommit;
    impl model::Observer for OneCommit {
        const COUNTER_LIMIT: u64 = 1;
        fn step(_: model::Step) {}
    }
    type B = model::Tl2<OneCommit>;
    let db = store!(B, HostWaitPort::new());
    let rt = AsyncRuntime::builder(db).max_attempts(8).build().unwrap();
    let mut manager = Manager::<B>::new(policy()).unwrap();
    {
        let mut worker = rt.worker().unwrap();
        let call = journal::append::bind(rt.store(), 7, false, false).unwrap();
        let run = ready(worker.run_with_growth_async(call, &mut manager, GROW, NOW)).unwrap();
        let AsyncGrowthStatus::Failure(GrowthStatus::Publish(failure)) = run.status else {
            panic!("expected publication to exhaust the version")
        };
        assert_eq!(failure.error, GrowthError::Stm(Error::VersionExhausted));
        assert!(matches!(
            run.user.last.unwrap().0.result,
            Err(GrowableError::PoolExhausted(_))
        ));
        assert_eq!((run.additions, run.resubmissions), (0, 0));
        assert_eq!(
            (run.user_counts.attempts, run.management_counts.attempts),
            (1, 2)
        );
        failure.prepared.park().unwrap();
        assert_eq!(rt.store().management().storage_info().unwrap().published, 0);
    }
    let mut db = rt.into_store();
    db.close_waiters();
    db.rebase().unwrap();
    let Some(Resumed::Prepared(right)) = db.resume_growth().unwrap() else {
        panic!("missing parked publication")
    };
    right.publish(&mut manager).result.unwrap();
    assert_eq!(db.management().storage_info().unwrap().published, 1);
    let values = db.into_values().unwrap();
    assert_eq!(values.count, 0);
    assert!(values.items().next().is_none());
}

#[test]
fn closing_after_publication_does_not_count_an_unissued_request() {
    let db = store!(SsStm, HostWaitPort::new());
    let rt = AsyncRuntime::builder(db).max_attempts(8).build().unwrap();
    let mut manager = Manager::<SsStm>::new(policy()).unwrap();
    let mut worker = rt.worker().unwrap();
    let call = journal::append::bind(rt.store(), 7, false, false).unwrap();
    let mut task = pin!(worker.run_with_growth_async(call, &mut manager, GROW, NOW));
    let mut cx = Context::from_waker(std::task::Waker::noop());
    assert!(task.as_mut().poll(&mut cx).is_pending());
    rt.store().close_waiters();
    let Poll::Ready(Ok(run)) = task.as_mut().poll(&mut cx) else {
        panic!()
    };
    assert_eq!(run.user.error, Some(WaitError::Maintenance));
    assert_eq!(
        (run.additions, run.resubmissions, run.user_counts.attempts),
        (1, 0, 1)
    );
}

#[cfg(feature = "version-groups")]
#[test]
fn grouped_leader_returns_a_shortage_before_the_issuer_grows() {
    use handoff::*;
    use std::thread;
    use stm_backends::model::FixedFixture;
    use stm_spi::VersionGroups;

    stm::stm_module! {
        pub mod grouped {
            pub shared {
                count: u64 = 0,
                #[growable]
                items: List<u64, 65>,
            }
            pub transaction hold() -> u64 {
                write(count, 0u64);
                read(count)
            }
            pub transaction append(value: u64) -> u64 {
                write(count,read(count)+1u64);
                items.push_back(value);
                read(count)
            }
        }
    }
    use grouped::*;
    type B = <stm_backends::GroupedSsStm<__VersionGroups> as FixedFixture>::Instrumented<Gate>;
    assert_eq!(__VersionGroups::FIXED, [(0, 0), (1, 0)]);
    assert_eq!(__VersionGroups::NODE_HEADS[4], 3);
    let builder = Stm::<B>::hosted(Host);
    let bytes = builder.maximum_bytes().unwrap();
    let db = builder
        .budget(bytes)
        .new()
        .unwrap()
        .with_waiters::<1, _>(HostWaitPort::new());
    let rt = AsyncRuntime::builder(db)
        .max_attempts(2)
        .max_delegates(2)
        .build()
        .unwrap();
    thread::scope(|scope| {
        let db = rt.store();
        let append = move |value| append::bind(db, value).unwrap();
        let (lock, locked, unlock) = gate(0);
        let holder = scope.spawn(move || {
            PAUSE.set(Some(lock));
            let mut cx = grouped::Context::<B>::new();
            assert_eq!(hold::bind(db).unwrap().run(&mut cx, policy()).result, Ok(0));
        });
        locked.recv_timeout(TIMEOUT).unwrap();
        let mut leader = rt.worker().unwrap();
        let mut member = rt.worker().unwrap();
        for w in [&mut leader, &mut member] {
            for _ in 0..32 {
                let (report, _) = ready(w.run_report_async(append(1))).unwrap();
                assert_eq!((report.attempts, report.conflicts), (2, 2));
            }
            assert!(w.delegation_enabled());
        }
        // The second observation of the odd version is inside the leader turn.
        let (pause, elected, release) = gate(1);
        let leader = scope.spawn(move || {
            PAUSE.set(Some(pause));
            let (report, role) = ready(leader.run_report_async(append(2))).unwrap();
            assert!(matches!(role, Role::Leader(_)));
            assert_eq!((report.attempts, report.conflicts), (2, 2));
        });
        elected.recv_timeout(TIMEOUT).unwrap();
        let signal = Arc::default();
        let value = 0x0123_4567_89ab_cdef;
        let mut manager = Manager::<B>::new(policy()).unwrap();
        let mut task = pin!(member.run_with_growth_async(append(value), &mut manager, GROW, NOW));
        assert!(drive(task.as_mut(), &signal).is_pending());
        unlock.send(()).unwrap();
        holder.join().unwrap();
        release.send(()).unwrap();
        leader.join().unwrap();
        assert!(signal.0.load(SeqCst));
        assert_eq!(db.management().storage_info().unwrap().published, 0);
        let Poll::Ready(Ok(run)) = drive(task.as_mut(), &signal) else {
            panic!("issuer did not resume")
        };
        assert!(matches!(run.status, AsyncGrowthStatus::Complete));
        assert_eq!((run.additions, run.resubmissions), (1, 1));
        assert_eq!(
            (run.user_counts.attempts, run.user_counts.conflicts),
            (3, 1)
        );
        assert_eq!(run.user.last.unwrap().0.result, Ok(1));
    });
    let values = rt.into_store().into_values().unwrap();
    assert_eq!(values.count, 1);
    assert!(values.items().eq([0x0123_4567_89ab_cdef]));
}
