//! Public event-loop API, with real transaction bodies and one reusable slot.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;
mod probe;

use std::cell::Cell;
use stm::{
    AttemptLog, Backend, ConflictReason, Error, Fault, Policy, SegmentedError, WaitError,
    WaitPolicy, WaitPoll, containers::Failure, spi::WaitPort,
};
use stm_reference::containers::{Model, Value};

#[derive(Default)]
struct Events {
    storage: stm::spi::WaitStorage<1, 64>,
    live: Cell<bool>,
    wakes: Cell<u32>,
}

impl WaitPort<1> for Events {
    fn storage(&self) -> stm::spi::WaitStorageRef<'_> {
        self.storage.as_ref()
    }
    fn register(&self, slot: usize) {
        assert_eq!(slot, 0);
        assert!(!self.live.replace(true));
    }
    fn unregister(&self, slot: usize) {
        assert_eq!(slot, 0);
        assert!(self.live.replace(false));
    }
    fn wake(&self, slot: usize) {
        assert_eq!(slot, 0);
        assert!(self.live.get());
        self.wakes.set(self.wakes.get() + 1);
    }
}

fn policy() -> Policy {
    Policy::max_attempts(2)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

fn wait() -> WaitPolicy {
    WaitPolicy::max_resubmissions(2)
}

macro_rules! pending {
    ($poll:expr) => {
        match $poll {
            WaitPoll::Pending(handle) => handle,
            WaitPoll::Ready(report) => panic!("expected a pending request: {:?}", report.last),
        }
    };
}

macro_rules! ready {
    ($poll:expr) => {
        match $poll {
            WaitPoll::Ready(report) => report,
            WaitPoll::Pending(_) => panic!("unexpected pending request"),
        }
    };
}

macro_rules! fixture {
    ($($tokens:tt)*) => {
        stm::stm_module! { $($tokens)* }
        const SOURCE: &str = stringify!($($tokens)*);
    };
}

fixture! {
    pub mod jobs {
        pub shared { marker: u32 = 0, q: Queue<u32, 1> }
        pub transaction take() -> u32 {
            write(marker, read(marker) + 1);
            if q.len() == 0 { retry(); }
            if read(marker) > 10 { return q.pop_front() + 1; }
            q.pop_front()
        }
        pub transaction put(x: u32) -> u32 {
            q.push_back(x);
            q.len()
        }
        pub transaction observe() -> u32 { read(marker) }
        pub transaction self_read() -> u32 {
            write(marker, 1);
            check(read(marker) == 0);
            0
        }
        pub transaction fail() -> u32 {
            write(marker, 99);
            abort(7);
        }
    }
}

fn queue<B: Backend>(module: &stm_compiler::containers::Module, metered: bool)
where
    for<'a> B::Tx<'a, { jobs::CELLS }, { jobs::READ_BOUND }, { jobs::WRITE_BOUND }>: AttemptLog,
{
    use jobs::*;
    let events = Events::default();
    let db = Stm::<B>::new().unwrap().with_waiters::<1, _>(&events);
    let mut cx = Context::<B>::new();
    let mut other = Context::<B>::new();
    let mut model = Model::new(&module.store)
        .with_initial(vec![vec![Value::U32(0)]])
        .unwrap();
    let mut reference = |name: &str, inputs: &[Value]| {
        let op = module.transactions.iter().find(|t| t.name == name).unwrap();
        model.run_body(&op.args, &op.code, inputs, &mut ())
    };
    let take = || take::bind(&db).unwrap();
    // The longer return path is never taken. K - 1 forces metering on the
    // initial request, the registration recheck and the successful wake.
    let budget = if metered { take::K - 1 } else { take::K };
    let handle = pending!(take().poll(&mut cx, policy().with_instruction_budget(budget), wait()));
    for _ in 0..2 {
        assert_eq!(reference("take", &[]), Err(stm_spi::BodyExit::Retry));
    }
    assert_eq!(handle.stats().attempts, 2);
    assert!(events.live.get());
    let observe = || observe::bind(&db).unwrap();
    assert_eq!(
        observe()
            .run(&mut other, policy())
            .result
            .map(Value::U32)
            .unwrap(),
        reference("observe", &[]).unwrap()
    );
    assert_eq!(
        fail::bind(&db).unwrap().run(&mut other, policy()).result,
        Err(Failure::Stm(Fault::Aborted(7)))
    );
    assert_eq!(
        take().run(&mut other, policy()).result,
        Err(Failure::Stm(Fault::WouldBlock))
    );
    let full = ready!(take().poll(&mut other, policy(), wait()));
    assert_eq!(full.error, Some(WaitError::WaiterFull));
    assert_eq!(events.wakes.get(), 0);
    let handle = pending!(handle.resume());
    assert_eq!((handle.stats().attempts, handle.stats().spurious), (2, 1));

    let call = put::bind(&db, 42).unwrap();
    let update = if metered {
        call.run_metered(&mut other, policy())
    } else {
        call.run(&mut other, policy())
    };
    assert_eq!(
        update.result.map(Value::U32).unwrap(),
        reference("put", &[Value::U32(42)]).unwrap()
    );
    assert_eq!(events.wakes.get(), 1);
    let report = ready!(handle.resume());
    assert_eq!(report.error, None);
    let last = report.last.unwrap();
    assert_eq!(
        last.result.map(Value::U32).unwrap(),
        reference("take", &[]).unwrap()
    );
    let s = report.stats;
    // DCTL can reject a peer's version on the first attempt after a wake.
    assert_eq!(s.attempts, 2 + u64::from(last.attempts));
    assert_eq!(s.conflicts, u64::from(last.conflicts));
    assert_eq!(
        (s.attempts - s.conflicts, s.retries, s.resubmissions),
        (3, 2, 2)
    );
    assert_eq!((s.suspensions, s.wakes, s.spurious), (2, 2, 1));
    assert!(!s.saturated);
    assert!(!events.live.get());
    assert_eq!(observe().run(&mut cx, policy()).result, Ok(1));
    let values = db.into_values();
    assert_eq!(values.marker, 1);
    assert!(values.q().eq([]));
}

#[test]
fn empty_queue_rechecks_after_registration_then_resumes_once_after_ordinary_commit() {
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    backends::for_backends!(B => {
        queue::<B>(&module, false);
        queue::<B>(&module, true);
    });
}

#[test]
fn only_shared_reads_allow_waiting_and_limits_release_the_slot_and_context() {
    use jobs::*;
    let events = Events::default();
    let db = Stm::<stm_backends::GlobalLock>::new()
        .unwrap()
        .with_waiters::<1, _>(&events);
    let mut cx = Context::<stm_backends::GlobalLock>::new();
    let no_read = ready!(
        self_read::bind(&db)
            .unwrap()
            .poll(&mut cx, policy(), wait())
    );
    assert_eq!(no_read.error, Some(WaitError::EmptyReadSet));
    assert_eq!(no_read.stats.attempts, 1);
    let take = || take::bind(&db).unwrap();
    for cap in 0..=1 {
        let report = ready!(take().poll(&mut cx, policy(), WaitPolicy::max_resubmissions(cap)));
        assert_eq!(report.error, Some(WaitError::ResubmissionLimit));
        assert_eq!(
            report.last.unwrap().result,
            Err(Failure::Stm(Fault::WouldBlock))
        );
        assert_eq!(
            (report.stats.attempts, report.stats.resubmissions),
            (u64::from(cap) + 1, cap)
        );
        assert!(!events.live.get());
    }
    let budget = ready!(take().poll(&mut cx, policy().with_instruction_budget(1), wait()));
    assert_eq!(budget.error, None);
    assert_eq!(
        budget.last.unwrap().result,
        Err(Failure::Stm(Fault::Budget))
    );
    let handle = pending!(take().poll(&mut cx, policy(), wait()));
    assert_eq!(handle.cancel().error, Some(WaitError::Cancelled));
    assert!(!events.live.get());
    assert_eq!(
        observe::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(0)
    );
}

#[test]
fn failed_commit_does_not_notify_and_attempts_reset_on_resubmission() {
    use jobs::*;
    // Each worker's first commit is rejected. The first two take requests
    // abort on their condition, leaving the rejection for the woken request.
    type B = probe::Probe<1>;
    let events = Events::default();
    let db = Stm::<B>::new().unwrap().with_waiters::<1, _>(&events);
    let mut cx = Context::<B>::new();
    let mut producer = Context::<B>::new();
    let handle = pending!(take::bind(&db).unwrap().poll(&mut cx, policy(), wait()));
    let put = || put::bind(&db, 11).unwrap();
    let conflict = ready!(put().poll(&mut producer, Policy::max_attempts(1).unwrap(), wait()));
    assert_eq!(conflict.error, None);
    assert_eq!(
        conflict.last.unwrap().result,
        Err(Failure::RetryLimit {
            last: ConflictReason::Validation
        })
    );
    assert_eq!(
        (conflict.stats.conflicts, conflict.stats.resubmissions),
        (1, 0)
    );
    assert_eq!(events.wakes.get(), 0);
    assert!(handle.registration().is_armed().unwrap());
    assert_eq!(put().run(&mut producer, policy()).result, Ok(1));
    assert_eq!(events.wakes.get(), 1);
    let report = ready!(handle.resume());
    let last = report.last.unwrap();
    assert_eq!((last.result, last.attempts, last.conflicts), (Ok(11), 2, 1));
    assert_eq!(
        (
            report.stats.attempts,
            report.stats.conflicts,
            report.stats.resubmissions
        ),
        (4, 1, 2)
    );
    assert!(!events.live.get());
    assert_eq!(db.into_values().marker, 1);
}

// Run the same rollback sequence against a single-node fixed pool and a
// fully published one-segment pool. The latter starts with a metadata read.
macro_rules! pool_module {
    ($module:ident, $kind:ident, $($n:tt),+) => {
        stm::stm_module! {
            pub mod $module {
                pub layout One { nodes: $kind<$($n,)+ u32, FreeList> }
                pub transaction install(p: $kind<$($n,)+ u32>, block: bool) -> u32 {
                    let a = alloc(p);
                    write(p[a], 17);
                    write(p.root, a);
                    if block { retry(); }
                    read(p[a])
                }
                pub transaction remove(p: $kind<$($n,)+ u32>, block: bool) -> u32 {
                    let a = read(p.root);
                    let value = read(p[a]);
                    write(p.root, null(p));
                    free(p, a);
                    check(!block);
                    value
                }
                pub transaction no_read(p: $kind<$($n,)+ u32>) -> u32 {
                    retry();
                }
            }
        }
    };
}

pool_module!(fixed, Pool, 1);
pool_module!(segmented, SegmentedPool, 1, 1);

macro_rules! rollback {
    ($pool:ident, $backend:ty, $layout:expr, $shortage:pat) => {{
        use $pool::*;
        let events = Events::default();
        let db = Stm::<$backend>::with_layout($layout)
            .unwrap()
            .with_waiters::<1, _>(&events);
        let mut cx = Context::<$backend, 24, 24>::new();
        let mut other = Context::<$backend, 24, 24>::new();
        let install = |block| install::bind_wait(&db, db.nodes(), block).unwrap();
        let remove = |block| remove::bind_wait(&db, db.nodes(), block).unwrap();
        let empty = no_read::bind_wait(&db, db.nodes()).unwrap();
        let report = ready!(empty.poll(&mut cx, policy(), wait()));
        assert_eq!(report.error, Some(WaitError::EmptyReadSet));
        assert!(!events.live.get());

        // Leave enough budget for the short retry path, forcing metering
        // on every request. A pending allocation leaves the node available.
        let metered = policy().with_instruction_budget(install::Bounds::<stm::FreeList>::K - 1);
        let handle = pending!(install(true).poll(&mut cx, metered, wait()));
        assert_eq!(install(false).run(&mut other, policy()).result, Ok(17));
        assert_eq!(events.wakes.get(), 1);
        let report = ready!(handle.resume());
        assert_eq!(report.error, None);
        assert_eq!(report.stats.retries, 2);
        assert!(matches!(report.last.unwrap().result, Err($shortage)));
        assert!(!events.live.get());

        // Pending frees must leave both ownership and payload intact.
        let handle = pending!(remove(true).poll(&mut cx, policy(), wait()));
        let failed = ready!(install(false).poll(&mut other, policy(), wait()));
        assert_eq!(failed.error, None);
        assert_eq!(failed.stats.retries, 0);
        assert!(matches!(failed.last.unwrap().result, Err($shortage)));
        assert_eq!(events.wakes.get(), 1);
        assert!(handle.registration().is_armed().unwrap());
        drop(handle);
        assert!(!events.live.get());
        assert_eq!(remove(false).run(&mut cx, policy()).result, Ok(17));
        assert_eq!(install(false).run(&mut cx, policy()).result, Ok(17));
    }};
}

#[test]
fn pool_edits_roll_back_and_exhaustion_ends_waiting_without_an_extra_retry() {
    backends::for_backends!(B => {
        rollback!(fixed, B, fixed::One::empty(), Error::WouldBlock);
        rollback!(
            segmented, B, stm_host::segmented(segmented::One::new().initial_segments(1)),
            SegmentedError::PoolExhausted { required: 1, .. }
        );
    });
}

stm::stm_module! {
    pub mod ring {
        pub store { q: RingQueue<u32, 1> }
        pub transaction get() -> u32 { q.pop_front() }
        pub transaction guarded() -> u32 {
            check(q.len() != 0);
            q.pop_front()
        }
        pub transaction put() -> u32 {
            q.push_back(8);
            q.len()
        }
    }
}

#[test]
fn explicit_container_errors_are_terminal_even_while_a_guarded_call_waits() {
    use ring::*;
    type B = stm_backends::GlobalLock;
    let events = Events::default();
    let db = Stm::<B>::new().with_waiters::<1, _>(&events);
    let mut cx = Context::<B, 8, 8>::new();
    let mut other = Context::<B, 8, 8>::new();
    let put = || put::bind(&db).unwrap();
    let handle = pending!(guarded::bind(&db).unwrap().poll(&mut cx, policy(), wait()));
    let empty = ready!(get::bind(&db).unwrap().poll(&mut other, policy(), wait()));
    assert_eq!(empty.error, None);
    assert_eq!(empty.last.unwrap().result, Err(Failure::Empty));
    assert_eq!(events.wakes.get(), 0);
    assert_eq!(put().run_metered(&mut other, policy()).result, Ok(1));
    let full = ready!(put().poll(&mut other, policy(), wait()));
    assert_eq!(full.error, None);
    assert_eq!(full.last.unwrap().result, Err(Failure::Full));
    assert_eq!(ready!(handle.resume()).last.unwrap().result, Ok(8));
    assert!(!events.live.get());
}
