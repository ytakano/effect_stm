//! Generated growing calls with explicit scheduler ports and no host API.
#![cfg(all(feature = "delegation", feature = "ss-stm", feature = "version64"))]
#![forbid(unsafe_code)]

use effect_stm::{
    Backend, Error, Fault, GrowingSsStm,
    LogDelegation::{ActualCapacity, CommonCapacity},
    LogGrowthError, LogLimits, LogSide, LogStats,
    containers::Failure,
    delegation::{AsyncError, AsyncRuntime, Runtime, SingleKeyDelegation},
    logs::delegation::{Adapter, run_async, run_sync},
    spi::{WaitPort, WaitStorage, WaitStorageRef, WakerPort},
    stm_module,
};
use std::{
    pin::pin,
    sync::Mutex,
    task::{Context, Poll, Waker},
};

stm_module! {
    pub mod cells {
        pub shared { a: u32 = 0, b: u32 = 0 }
        pub transaction change(value: u32) -> u32 {
            write(a, read(a) + value);
            write(b, read(b) + value);
            read(a)
        }
        pub transaction current() -> u32 { read(a) }
    }
}

const LIMITS: LogLimits = LogLimits::new(2, 2, 1 << 16);

#[test]
fn borrowed_runtime_grows_only_the_short_side_and_keeps_the_budget_on_failure() {
    use LogGrowthError::*;
    let adapter = Adapter::<_, 1, 1>(cells::Stm::<GrowingSsStm>::new().unwrap());
    let other = cells::Stm::<GrowingSsStm>::new().unwrap();
    let runtime = Runtime::builder(&adapter)
        .max_delegates(2)
        .max_attempts(3)
        .delegation(SingleKeyDelegation)
        .instruction_budget(cells::change::K)
        .yield_hook(std::thread::yield_now)
        .build()
        .unwrap();
    let mut worker = runtime.worker().unwrap();
    let mut stats = LogStats::default();
    let foreign = cells::change::bind(&other, 1).unwrap();
    assert!(matches!(
        run_sync(&mut worker, foreign, CommonCapacity, &mut stats),
        Err(Error::ForeignStore)
    ));
    assert_eq!(stats, LogStats::default());
    let call = || cells::change::bind(&adapter.0, 5).unwrap();
    let first = run_sync(&mut worker, call(), CommonCapacity, &mut stats).unwrap();
    assert_eq!(first.report.result, Err(Failure::Stm(Fault::ReadFull)));
    assert_eq!(stats.attempts, 1);
    assert_eq!(stats.backend, GrowingSsStm::ID);
    let cx = worker.context_mut();
    assert_eq!(
        cx.grow_log(LogSide::Write, LIMITS, &mut stats),
        Err(Contract)
    );
    let inline = size_of::<<GrowingSsStm as Backend>::Scratch<1, 1>>();
    for (limits, reason) in [
        (
            LogLimits {
                max_reads: 1,
                ..LIMITS
            },
            InvalidLimits,
        ),
        (
            LogLimits {
                max_blocks: 0,
                ..LIMITS
            },
            BlockLimit,
        ),
        (
            LogLimits {
                max_resubmissions: 0,
                ..LIMITS
            },
            ResubmissionLimit,
        ),
        (
            LogLimits {
                max_bytes: inline,
                ..LIMITS
            },
            ByteLimit,
        ),
    ] {
        assert_eq!(cx.grow_log(LogSide::Read, limits, &mut stats), Err(reason));
        assert_eq!(cx.log_capacity(), (1, 1));
        assert_eq!(cx.allocated_bytes(), 0);
    }
    cx.grow_log(LogSide::Read, LIMITS, &mut stats).unwrap();
    assert_eq!(cx.log_capacity(), (2, 1));
    assert_eq!(stats.resubmissions, 0);
    assert_eq!(
        cx.grow_log(LogSide::Read, LIMITS, &mut stats),
        Err(Contract)
    );

    let second = run_sync(&mut worker, call(), CommonCapacity, &mut stats).unwrap();
    assert_eq!(second.report.result, Err(Failure::Stm(Fault::WriteFull)));
    let cx = worker.context_mut();
    let bytes = cx.allocated_bytes();
    assert!(bytes > 0);
    assert_eq!((stats.resubmissions, stats.capacity_skips), (1, 1));
    for (limits, reason) in [
        (
            LogLimits {
                max_resubmissions: 1,
                ..LIMITS
            },
            ResubmissionLimit,
        ),
        (
            LogLimits {
                max_blocks: 1,
                ..LIMITS
            },
            BlockLimit,
        ),
        (
            LogLimits {
                max_bytes: inline + bytes - 1,
                ..LIMITS
            },
            ByteLimit,
        ),
    ] {
        assert_eq!(cx.grow_log(LogSide::Write, limits, &mut stats), Err(reason));
        assert_eq!(cx.log_capacity(), (2, 1));
        assert_eq!(cx.allocated_bytes(), bytes);
    }
    cx.grow_log(LogSide::Write, LIMITS, &mut stats).unwrap();
    let committed = run_sync(&mut worker, call(), CommonCapacity, &mut stats).unwrap();
    assert_eq!(committed.report.result, Ok(5));
    assert_eq!(
        (stats.attempts, stats.resubmissions, stats.conflicts),
        (3, 2, 0)
    );
    assert_eq!(
        (
            stats.read_growths,
            stats.write_growths,
            stats.capacity_skips
        ),
        (1, 1, 2)
    );
    assert_eq!((stats.usage.reads, stats.usage.writes), (2, 2));
    assert_eq!(
        stats.allocated_bytes,
        worker.context_mut().allocated_bytes()
    );
    assert!(stats.peak_bytes >= stats.allocated_bytes);
    let current = cells::current::bind(&adapter.0).unwrap();
    let mut short = LogStats::default();
    let result = run_sync(&mut worker, current, CommonCapacity, &mut short).unwrap();
    assert_eq!(result.report.result, Ok(5));
    assert_eq!(short.capacity_skips, 0);
    worker.context_mut().release_log_blocks();
    assert_eq!(worker.context_mut().log_capacity(), (1, 1));
    assert_eq!(worker.context_mut().allocated_bytes(), 0);
    drop(worker);
    drop(runtime);
    let state = adapter.0.into_values();
    assert_eq!((state.a, state.b), (5, 5));
}

#[derive(Default)]
struct Replies {
    storage: WaitStorage<1>,
    slots: [Mutex<Option<Waker>>; 2],
}

impl WaitPort<2> for Replies {
    fn storage(&self) -> WaitStorageRef<'_> {
        self.storage.as_ref()
    }
    fn register(&self, _: usize) {}
    fn unregister(&self, slot: usize) {
        self.slots[slot].lock().unwrap().take();
    }
    fn wake(&self, slot: usize) {
        let waker = self.slots[slot].lock().unwrap().clone();
        if let Some(waker) = waker {
            waker.wake()
        }
    }
}

impl WakerPort<2> for Replies {
    fn register_waker(&self, slot: usize, waker: &Waker) {
        *self.slots[slot].lock().unwrap() = Some(waker.clone());
    }
}

fn ready<F: Future>(future: F) -> F::Output {
    let Poll::Ready(output) = pin!(future).poll(&mut Context::from_waker(Waker::noop())) else {
        panic!("a single worker cannot hand off to a peer");
    };
    output
}

#[test]
fn owned_runtime_uses_its_reply_port_and_rejects_foreign_bindings() {
    let db = cells::Stm::<GrowingSsStm>::new().unwrap();
    let runtime = AsyncRuntime::builder(Adapter::<_, 1, 1>(db))
        .reply_port(Replies::default())
        .max_attempts(3)
        .max_delegates(2)
        .instruction_budget(cells::change::K)
        .build()
        .unwrap();
    let mut worker = runtime.worker().unwrap();
    let mut stats = LogStats::default();
    let other = cells::Stm::<GrowingSsStm>::new().unwrap();
    let foreign = cells::change::bind(&other, 3).unwrap();
    assert!(matches!(
        ready(run_async(&mut worker, foreign, ActualCapacity, &mut stats)),
        Err(AsyncError::ForeignStore)
    ));
    assert_eq!(stats, LogStats::default());
    let call = || cells::change::bind(&runtime.store().0, 7).unwrap();
    for (side, failure) in [
        (LogSide::Read, Fault::ReadFull),
        (LogSide::Write, Fault::WriteFull),
    ] {
        let request = ready(run_async(&mut worker, call(), ActualCapacity, &mut stats)).unwrap();
        assert_eq!(request.report.result, Err(Failure::Stm(failure)));
        worker
            .context_mut()
            .grow_log(side, LIMITS, &mut stats)
            .unwrap();
    }
    let request = ready(run_async(&mut worker, call(), ActualCapacity, &mut stats)).unwrap();
    assert_eq!(request.report.result, Ok(7));
    assert_eq!(
        (stats.attempts, stats.resubmissions, stats.capacity_skips),
        (3, 2, 0)
    );
    drop(worker);
    let state = runtime.into_store().0.into_values();
    assert_eq!((state.a, state.b), (7, 7));
}
