#![forbid(unsafe_code)]
#![cfg(all(feature = "std", feature = "ss-stm"))]

use effect_stm::{
    Error, WaitError,
    alloc::{GrowthError, GrowthStatus, Host},
    client::{ExecutionError, SetupError},
    delegation::{AsyncConfigError, ConfigError, MAX_DELEGATES},
    dispatch::{AsyncWaitStore, SharedError},
    prelude::*,
};
use std::{
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    task::{Context, Poll, Wake},
    thread,
    time::{Duration, Instant},
};

stm_module! {
    pub mod jobs {
        pub shared { pending: Queue<u32, 32> }
        pub transaction take() -> u32 {
            check(pending.len() > 0);
            pending.pop_front()
        }
        pub transaction put(value: u32) -> u32 {
            pending.push_back(value);
            pending.len()
        }
        pub transaction fill() -> u32 {
            for i in 0..32 { pending.push_back(i); }
            pending.len()
        }
    }
}

#[test]
fn delegated_workers_share_the_module_budget_and_overflow_runs_directly() {
    for capacity in [0, MAX_DELEGATES + 1] {
        assert!(matches!(
            jobs::builder().delegation(capacity).build(),
            Err(SetupError::Delegation(AsyncConfigError::Config(
                ConfigError::Delegates
            )))
        ));
    }
    let db = jobs::builder().delegation(1).build().unwrap();
    {
        let mut first = db.worker().unwrap();
        let mut overflow = db.worker().unwrap();
        assert!(matches!(
            first.take(),
            Err(ExecutionError::Dispatched(SharedError::Stm(
                Error::WouldBlock
            )))
        ));
        assert!(jobs::fill::K > Policy::max_attempts(1).unwrap().instruction_budget());
        assert_eq!(first.fill().unwrap(), 32);
        assert!(matches!(
            first.put(42),
            Err(ExecutionError::Dispatched(SharedError::Container(
                Failure::Full
            )))
        ));
        assert_eq!(overflow.take().unwrap(), 0);
        assert_eq!(first.put(42).unwrap(), 32);
    }
    assert!(
        db.into_store()
            .into_values()
            .pending()
            .eq((1..32).chain([42]))
    );
}

#[test]
fn blocking_wait_observes_cross_thread_cancellation_then_reuses_the_worker() {
    let db = Arc::new(jobs::builder().delegation(2).waiters(1).build().unwrap());
    let reader = db.clone();
    let (send, recv) = mpsc::channel();
    let task = thread::spawn(move || {
        let mut worker = reader.worker().unwrap();
        send.send(worker.wait().take()).unwrap();
        worker.put(7).unwrap();
    });
    let port = db.store().registry().port();
    let timeout = Duration::from_secs(5);
    let start = Instant::now();
    loop {
        if let Some(ticket) = port.ticket(0) {
            assert!(ticket.cancel());
            break;
        }
        assert!(start.elapsed() < timeout);
        thread::yield_now();
    }
    assert_eq!(
        recv.recv_timeout(timeout).unwrap(),
        Err(ExecutionError::Wait(WaitError::Cancelled))
    );
    task.join().unwrap();
    assert!(port.ticket(0).is_none());
    assert_eq!(db.worker().unwrap().take().unwrap(), 7);
}

#[derive(Default)]
struct Signal(AtomicBool);

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.0.store(true, SeqCst);
    }
}

stm_module! {
    pub mod permits {
        pub shared { counts: [u32; 2] = [0, 0] }
        pub transaction available(i: u32) -> u32 {
            let n = read(counts[i]);
            check(n > 0);
            n
        }
        pub transaction take(i: u32) -> u32 {
            let n = read(counts[i]);
            if n == 0 { retry(); }
            write(counts[i], n - 1);
            n
        }
        pub transaction give(i: u32) -> u32 {
            let n = read(counts[i]) + 1;
            write(counts[i], n);
            n
        }
    }
}

#[test]
fn delegated_guarded_words_wake_only_on_the_requested_index_and_reuse_the_slot() {
    let db = permits::builder().waiters(1).delegation(2).build().unwrap();
    let signal = Arc::new(Signal::default());
    let waker = signal.clone().into();
    let mut cx = Context::from_waker(&waker);
    {
        let mut reader = db.worker().unwrap();
        let mut writer = db.worker().unwrap();
        {
            let mut task = pin!(async { reader.wait_async().available(1).await });
            assert!(task.as_mut().poll(&mut cx).is_pending());
            assert_eq!(writer.give(0), Ok(1));
            assert_eq!(writer.available(0), Ok(1));
            assert!(!signal.0.load(SeqCst));
            assert_eq!(writer.give(1), Ok(1));
            assert!(signal.0.swap(false, SeqCst));
            assert!(matches!(task.as_mut().poll(&mut cx), Poll::Ready(Ok(1))));
        }
        assert_eq!(reader.take(1), Ok(1));
        {
            let mut cancelled = pin!(async { reader.wait_async().take(1).await });
            assert!(cancelled.as_mut().poll(&mut cx).is_pending());
        }
        assert!(db.store().registry().port().ticket(0).is_none());
        let mut task = pin!(async { reader.wait_async().take(1).await });
        assert!(task.as_mut().poll(&mut cx).is_pending());
        assert_eq!(writer.take(0), Ok(1));
        assert!(!signal.0.load(SeqCst));
        assert_eq!(writer.give(1), Ok(1));
        assert!(signal.0.load(SeqCst));
        assert!(matches!(task.as_mut().poll(&mut cx), Poll::Ready(Ok(1))));
    }
    assert_eq!(db.into_store().into_values().counts, [0, 0]);
}

#[test]
fn waiting_workers_distinguish_condition_slots_and_reply_slots() {
    let db = jobs::builder().waiters(1).delegation(2).build().unwrap();
    let signal = Arc::new(Signal::default());
    let waker = signal.clone().into();
    let mut cx = Context::from_waker(&waker);
    {
        let mut reader = db.worker().unwrap();
        let mut writer = db.worker().unwrap();
        {
            let mut task = pin!(async { reader.wait_async().take().await });
            assert!(task.as_mut().poll(&mut cx).is_pending());
            assert!(!signal.0.load(SeqCst));
            assert!(matches!(
                writer.wait().take(),
                Err(ExecutionError::Wait(WaitError::WaiterFull))
            ));
            assert_eq!(writer.put(42).unwrap(), 1);
            assert!(signal.0.load(SeqCst));
            assert!(matches!(task.as_mut().poll(&mut cx), Poll::Ready(Ok(42))));
        }
        {
            let mut task = pin!(async { reader.wait_async().take().await });
            assert!(task.as_mut().poll(&mut cx).is_pending());
        }
        assert!(db.store().registry().port().ticket(0).is_none());
        assert_eq!(reader.put(7).unwrap(), 1);
        assert_eq!(writer.wait().take().unwrap(), 7);
    }
    assert!(db.into_store().into_values().pending().eq([]));
}

#[cfg(feature = "version-groups")]
stm_module! {
    pub mod mailbox {
        pub shared {
            permits: u32 = 0,
            #[growable]
            entries: List<u64, 65>,
        }
        pub transaction append(id: u64) -> u32 {
            entries.push_back(id);
            entries.len()
        }
        pub transaction available() -> u32 {
            let n = read(permits);
            check(n > 0);
            n
        }
        pub transaction give(limit: u32) -> u32 {
            let n = read(permits);
            if n < limit { write(permits, n + 1); }
            n
        }
        pub transaction take() -> u32 {
            let n = read(permits);
            if n == 0 { retry(); }
            write(permits, n - 1);
            n
        }
    }
}

#[cfg(feature = "version-groups")]
#[test]
fn growth_broadcast_rechecks_the_guard_and_keeps_the_original_wait_registration() {
    use effect_stm::{dispatch::AsyncStore, spi::VersionGroups};
    const ID: u64 = 1 << 35;
    assert_eq!(mailbox::__VersionGroups::NODE_HEADS[4], 3);
    fn backend<B: Backend>(_: &impl AsyncStore<Backend = B>) {}
    macro_rules! exercise {
        ($mode:ident, $backend:ty) => {{
            let rt = mailbox::builder()
                .$mode()
                .delegation(2)
                .waiters(1)
                .build()
                .unwrap();
            backend::<$backend>(rt.store());
            assert_eq!(rt.store().wait_buckets(), 0);
            let signal = Arc::new(Signal::default());
            let waker = signal.clone().into();
            let mut cx = Context::from_waker(&waker);
            {
                let mut reader = rt.worker().unwrap();
                let mut writer = rt.worker().unwrap();
                {
                    let mut task = pin!(reader.wait_async().available());
                    assert!(task.as_mut().poll(&mut cx).is_pending());
                    assert!(rt.store().registry().port().ticket(0).is_some());
                    assert_eq!(writer.give(0).unwrap(), 0);
                    assert!(!signal.0.load(SeqCst));
                    // Growth wakes every waiter. The guard must still be false.
                    assert_eq!(writer.append(ID).unwrap(), 1);
                    assert_eq!(rt.store().management().storage_info().unwrap().published, 1);
                    assert!(signal.0.swap(false, SeqCst));
                    assert!(task.as_mut().poll(&mut cx).is_pending());
                    assert!(rt.store().registry().port().ticket(0).is_some());
                    assert_eq!(writer.give(1).unwrap(), 0);
                    assert!(signal.0.swap(false, SeqCst));
                    assert!(matches!(task.as_mut().poll(&mut cx), Poll::Ready(Ok(1))));
                }
                assert_eq!(reader.take().unwrap(), 1);
                {
                    let mut task = pin!(reader.wait_async().take());
                    assert!(task.as_mut().poll(&mut cx).is_pending());
                    let ticket = rt.store().registry().port().ticket(0).unwrap();
                    assert_eq!(writer.append(ID + 1).unwrap(), 2);
                    assert!(signal.0.swap(false, SeqCst));
                    assert!(task.as_mut().poll(&mut cx).is_pending());
                    // The original ticket still identifies the rearmed waiter.
                    assert!(ticket.cancel());
                    assert!(signal.0.swap(false, SeqCst));
                    assert!(matches!(
                        task.as_mut().poll(&mut cx),
                        Poll::Ready(Err(ExecutionError::Wait(WaitError::Cancelled)))
                    ));
                }
                assert!(rt.store().registry().port().ticket(0).is_none());
                let mut task = pin!(reader.wait_async().take());
                assert!(task.as_mut().poll(&mut cx).is_pending());
                assert_eq!(writer.give(1).unwrap(), 0);
                assert!(signal.0.load(SeqCst));
                assert!(matches!(task.as_mut().poll(&mut cx), Poll::Ready(Ok(1))));
            }
            let values = rt.into_store().into_values().unwrap();
            assert_eq!(values.permits, 0);
            assert!(values.entries().eq([ID, ID + 1]));
        }};
    }
    exercise!(
        version_groups,
        stm_backends::GroupedSsStm<mailbox::__VersionGroups>
    );
    exercise!(without_version_groups, effect_stm::__DefaultBackend);
}

stm_module! {
    pub mod journal {
        pub shared {
            count: u32 = 0,
            open: bool = false,
            #[growable]
            entries: List<u32, 65>,
        }
        pub transaction append(value: u32) -> u32 {
            write(count, read(count) + 1);
            entries.push_back(value);
            check(read(open));
            read(count)
        }
        pub transaction start() -> u32 {
            write(open, true);
            read(count)
        }
    }
}

#[test]
fn growth_without_waiting_retries_only_the_shortage() {
    let db = journal::builder().delegation(2).build().unwrap();
    {
        let mut worker = db.worker().unwrap();
        assert!(matches!(
            worker.append(0),
            Err(ExecutionError::Dispatched(SharedError::Stm(
                Error::WouldBlock
            )))
        ));
        assert_eq!(db.store().management().storage_info().unwrap().published, 1);
        assert_eq!(worker.start().unwrap(), 0);
        for value in 1..=65 {
            assert_eq!(worker.append(value).unwrap(), value);
        }
        assert_eq!(db.store().management().storage_info().unwrap().published, 2);
    }
    let values = db.into_store().into_values().unwrap();
    assert_eq!(values.count, 65);
    assert!(values.entries().eq(1..=65));
}

#[test]
fn issuer_grows_then_waits_and_commits_the_original_input_once() {
    let db = journal::builder().delegation(2).waiters(1).build().unwrap();
    {
        let mut worker = db.worker().unwrap();
        let mut peer = db.worker().unwrap();
        let signal = Arc::new(Signal::default());
        let waker = signal.clone().into();
        let mut cx = Context::from_waker(&waker);
        let mut task = pin!(async { worker.wait_async().append(42).await });
        assert!(task.as_mut().poll(&mut cx).is_pending());
        assert!(signal.0.swap(false, SeqCst));
        assert_eq!(db.store().management().storage_info().unwrap().published, 1);
        // After growth the issuer yields once before the condition recheck.
        assert!(task.as_mut().poll(&mut cx).is_pending());
        assert!(signal.0.swap(false, SeqCst));
        assert!(task.as_mut().poll(&mut cx).is_pending());
        assert!(!signal.0.load(SeqCst));
        assert_eq!(peer.start().unwrap(), 0);
        assert!(signal.0.load(SeqCst));
        assert!(matches!(task.as_mut().poll(&mut cx), Poll::Ready(Ok(1))));
    }
    let values = db.into_store().into_values().unwrap();
    assert_eq!(values.count, 1);
    assert!(values.entries().eq([42]));
}

#[test]
fn management_failure_is_preserved_with_and_without_waiting() {
    let budget = journal::Stm::<effect_stm::__DefaultBackend>::hosted(Host)
        .initial_bytes()
        .unwrap();
    let db = journal::builder()
        .memory_budget(budget)
        .delegation(2)
        .waiters(1)
        .build()
        .unwrap();
    {
        let mut worker = db.worker().unwrap();
        for outcome in [worker.append(1), worker.wait().append(2)] {
            assert!(matches!(
                outcome,
                Err(ExecutionError::Growth(GrowthStatus::Reserve(
                    GrowthError::ByteBudget
                )))
            ));
        }
        assert_eq!(worker.start().unwrap(), 0);
    }
    let values = db.into_store().into_values().unwrap();
    assert_eq!(values.count, 0);
    assert!(values.entries().eq([]));
}
