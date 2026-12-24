#![forbid(unsafe_code)]
#![cfg(all(feature = "ss-stm", feature = "std"))]

use effect_stm::{
    WaitError,
    alloc::{Spare, TrimOutcome},
    client::{ExecutionError, WAIT},
    prelude::*,
};
use std::{
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    task::{Context, Poll, Wake, Waker},
};

stm_module! {
    pub mod jobs {
        pub shared {
            stage: u32 = 0,
            count: u32 = 0,
            #[growable]
            items: List<u32, 2>,
        }
        pub transaction put(id: u32) -> u32 {
            write(count, read(count) + 1);
            items.push_back(id);
            read(count)
        }
        pub transaction take() -> u32 {
            check(items.len() != 0);
            items.pop_front()
        }
        pub transaction advance(value: u32) -> u32 {
            write(stage, value);
            items.len()
        }
        pub transaction gated_put(id: u32) -> u32 {
            check(read(stage) > 0);
            write(count, read(count) + 1);
            items.push_back(id);
            check(read(stage) > 1);
            read(count)
        }
    }
}

#[derive(Default)]
struct Signal(AtomicBool);

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.0.store(true, SeqCst);
    }
}

#[test]
fn synchronous_wait_grows_and_full_rolls_back() {
    let db = jobs::builder().waiters(2).build().unwrap();
    let mut worker = db.worker().unwrap();
    assert_eq!(worker.wait().put(42).unwrap(), 1);
    assert_eq!(worker.put(43).unwrap(), 2);
    assert!(matches!(
        worker.wait().put(44),
        Err(ExecutionError::Transaction(Failure::Full))
    ));
    assert_eq!(worker.wait().take().unwrap(), 42);
    assert_eq!(worker.put(45).unwrap(), 3);
    let state = db.into_values().unwrap();
    assert_eq!(state.count, 3);
    assert!(state.items().eq([43, 45]));
}

#[test]
fn dropping_a_wait_releases_the_slot_and_worker() {
    let db = jobs::builder().waiters(1).build().unwrap();
    let mut reader = db.worker().unwrap();
    let mut writer = db.worker().unwrap();
    let signal = Arc::new(Signal::default());
    let waker = Waker::from(signal.clone());
    let mut cx = Context::from_waker(&waker);
    {
        let mut pending = pin!(reader.wait_async().take());
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        assert!(matches!(
            writer.wait().take(),
            Err(ExecutionError::Wait(WaitError::WaiterFull))
        ));
    }
    assert!(matches!(
        reader.take(),
        Err(ExecutionError::Transaction(Failure::Stm(Fault::WouldBlock)))
    ));
    {
        let mut pending = pin!(reader.wait_async().take());
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        assert_eq!(writer.put(42).unwrap(), 1);
        assert!(signal.0.load(SeqCst));
        assert!(matches!(
            pending.as_mut().poll(&mut cx),
            Poll::Ready(Ok(42))
        ));
    }
    assert_eq!(db.into_values().unwrap().items().len(), 0);
}

#[test]
fn cancelling_after_publication_keeps_the_segment_and_discards_the_request() {
    let db = jobs::builder().waiters(1).build().unwrap();
    let mut worker = db.worker().unwrap();
    let signal = Arc::new(Signal::default());
    let waker = Waker::from(signal.clone());
    let mut cx = Context::from_waker(&waker);
    {
        let mut pending = pin!(worker.wait_async().put(17));
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        assert!(signal.0.load(SeqCst));
        assert_eq!(db.management().storage_info().unwrap().published, 1);
    }
    assert_eq!(worker.put(42).unwrap(), 1);
    assert!(db.into_values().unwrap().items().eq([42]));
}

#[test]
fn trim_during_yield_cannot_reset_the_growth_budget() {
    let db = jobs::builder().waiters(1).build().unwrap();
    let mut worker = db.worker().unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    {
        let mut pending = pin!(worker.wait_async().put(17));
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        // The first poll must release the segment and all management rights.
        let manager = db.management();
        let policy = Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(u32::MAX);
        let mut trim = manager.trim_manager::<18, 7>(policy, 1).unwrap();
        assert!(matches!(
            manager.try_trim(&mut trim, Spare::None).result,
            Ok(TrimOutcome::Removed { id: 0, .. })
        ));
        assert!(matches!(
            pending.as_mut().poll(&mut cx),
            Poll::Ready(Err(ExecutionError::GrowthLimit))
        ));
    }
    assert_eq!(db.management().storage_info().unwrap().published, 0);
    assert_eq!(worker.put(42).unwrap(), 1);
    assert!(db.into_values().unwrap().items().eq([42]));
}

#[test]
fn wait_budget_spans_growth_and_excludes_the_growth_resubmission() {
    let db = jobs::builder().waiters(1).build().unwrap();
    let mut worker = db.worker().unwrap();
    let mut controller = db.worker().unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    {
        let mut pending = pin!(worker.wait_async().gated_put(42));
        // The initial recheck, the wake that encounters the shortage,
        // and the recheck after publication consume three wait requests.
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        assert_eq!(controller.advance(1).unwrap(), 0);
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        assert_eq!(db.management().storage_info().unwrap().published, 1);
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        for _ in 4..WAIT.limit() {
            assert_eq!(controller.advance(1).unwrap(), 0);
            assert!(pending.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(controller.advance(1).unwrap(), 0);
        assert!(matches!(
            pending.as_mut().poll(&mut cx),
            Poll::Ready(Err(ExecutionError::Wait(WaitError::ResubmissionLimit)))
        ));
    }
    assert_eq!(controller.advance(2).unwrap(), 0);
    assert_eq!(worker.wait().gated_put(43).unwrap(), 1);
    assert!(db.into_values().unwrap().items().eq([43]));
}

#[test]
fn a_reservation_interrupted_by_maintenance_can_be_recovered() {
    use effect_stm::alloc::{GrowthError, GrowthStatus, Manager, Resumed};

    struct CloseOnWake<F>(F);
    impl<F: Fn() + Send + Sync + 'static> Wake for CloseOnWake<F> {
        fn wake(self: Arc<Self>) {
            (self.0)();
        }
    }

    let db = Arc::new(jobs::builder().waiters(1).build().unwrap());
    {
        // A reservation notifies the reader before preparation starts.
        let weak = Arc::downgrade(&db);
        let waker = Waker::from(Arc::new(CloseOnWake(move || {
            weak.upgrade().unwrap().close_waiters();
        })));
        let mut reader = db.worker().unwrap();
        let mut pending = pin!(reader.wait_async().take());
        assert!(
            pending
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );

        let mut writer = db.worker().unwrap();
        let Err(ExecutionError::Growth(GrowthStatus::Prepare(report))) = writer.put(42) else {
            panic!("preparation must return the interrupted reservation");
        };
        let failure = report.result.unwrap_err();
        assert_eq!(failure.error, GrowthError::InProgress);
        assert!(failure.pending.park().is_ok());
        assert!(matches!(
            pending.as_mut().poll(&mut Context::from_waker(&waker)),
            Poll::Ready(Err(ExecutionError::Wait(WaitError::Maintenance)))
        ));
    }
    let mut db = Arc::try_unwrap(db).ok().unwrap();
    db.rebase().unwrap();
    let mut manager = Manager::new(Policy::max_attempts(3).unwrap()).unwrap();
    let Some(Resumed::Cancel(right)) = db.resume_growth().unwrap() else {
        panic!("missing cancellation right");
    };
    right.resume(&mut manager).result.unwrap();
    assert!(db.resume_growth().unwrap().is_none());
    assert_eq!(db.worker().unwrap().put(7).unwrap(), 1);
    assert!(db.into_values().unwrap().items().eq([7]));
}
