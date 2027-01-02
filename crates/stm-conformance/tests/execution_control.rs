//! Exercise local control through generated fixed-store calls and wait ports.
#![forbid(unsafe_code)]

use effect_stm::{Controlled, LocalControl};
use std::{cell::Cell, marker::PhantomData};
use stm::{
    AttemptLog, Backend, ConflictReason, Counters, Fault, Policy, WaitPolicy, WaitPoll,
    containers::{Failure, Report},
    spi::{WaitPort, WaitStorage, WaitStorageRef},
};

stm::stm_module! {
    pub mod bank {
        pub shared { value: u32 = 0, mirror: u32 = 0 }

        pub transaction fail(mode: u32) -> u32 {
            write(value, read(value) + 1);
            if mode == 0 { retry(); }
            if mode == 1 { abort(7); }
            mode - 3
        }
        pub transaction update() -> u32 {
            let next = read(value) + 1;
            write(value, next);
            write(mirror, next);
            next
        }
        pub transaction put(n: u32) -> u32 {
            write(value, n);
            n
        }
        pub transaction total() -> u32 { read(value) + read(mirror) }
        pub transaction wait_for_update() -> u32 {
            let n = read(value);
            if n == 0 { retry(); }
            n
        }
    }
}
use bank::*;

struct Port;
struct Guard(PhantomData<*mut ()>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Trace {
    enters: u32,
    exits: u32,
    invalid_order: bool,
}

thread_local! {
    static TRACE: Cell<Trace> = Cell::default();
}

impl LocalControl for Port {
    type Guard = Guard;
    fn enter() -> Guard {
        let mut trace = TRACE.get();
        trace.invalid_order |= trace.enters != trace.exits;
        trace.enters = trace.enters.saturating_add(1);
        TRACE.set(trace);
        Guard(PhantomData)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut trace = TRACE.get();
        trace.exits = trace.exits.saturating_add(1);
        trace.invalid_order |= trace.enters != trace.exits;
        TRACE.set(trace);
    }
}

fn check(count: u32) {
    assert_eq!(
        TRACE.take(),
        Trace {
            enters: count,
            exits: count,
            invalid_order: false
        }
    );
}

fn policy() -> Policy {
    Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

fn once(report: Report<u32>, expected: Result<u32, Fault>, entries: u32) {
    check(entries);
    assert_eq!(report.result, expected.map_err(Failure::Stm));
    assert_eq!(
        (report.attempts, report.conflicts, report.reasons),
        (1, 0, [0; 5])
    );
}

// Only Global Lock and immediate-abort 2PLSF cover the body after its first
// shared read. All other guards should remain absent on these body exits.
fn body_exits<B: Backend>(on_read: u32) {
    let p = policy();
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    for (i, fault) in [Fault::WouldBlock, Fault::Aborted(7), Fault::Arithmetic]
        .into_iter()
        .enumerate()
    {
        let call = fail::bind(&db, i as u32).unwrap();
        once(call.run(&mut cx, p), Err(fault), on_read);
        once(
            update::bind(&db).unwrap().run(&mut cx, p),
            Ok(i as u32 + 1),
            1,
        );
    }
    let update = update::bind(&db).unwrap();
    once(
        update.run_metered(&mut cx, p.with_instruction_budget(update::K - 1)),
        Err(Fault::Budget),
        on_read,
    );
    once(update.run_metered(&mut cx, p), Ok(4), 1);
    once(total::bind(&db).unwrap().run(&mut cx, p), Ok(8), on_read);
    let values = db.into_values();
    assert_eq!((values.value, values.mirror), (4, 4));

    let db = Stm::<B>::new().unwrap();
    let mut tiny = Context::<B, 1, 1>::new();
    once(
        total::bind(&db).unwrap().run(&mut tiny, p),
        Err(Fault::ReadFull),
        on_read,
    );
    once(
        update::bind(&db).unwrap().run(&mut tiny, p),
        Err(Fault::WriteFull),
        on_read,
    );
    once(
        wait_for_update::bind(&db).unwrap().run(&mut tiny, p),
        Err(Fault::WouldBlock),
        on_read,
    );
    once(put::bind(&db, 42).unwrap().run(&mut tiny, p), Ok(42), 1);
    let values = db.into_values();
    assert_eq!((values.value, values.mirror), (42, 0));
}

#[derive(Default)]
struct Events {
    storage: WaitStorage<1, 64>,
    registered: Cell<bool>,
    wake: Cell<Option<Trace>>,
}

impl WaitPort<1> for Events {
    fn storage(&self) -> WaitStorageRef<'_> {
        self.storage.as_ref()
    }

    fn register(&self, _: usize) {
        assert_eq!(TRACE.get().enters, TRACE.get().exits);
        assert!(!self.registered.replace(true));
    }

    fn unregister(&self, _: usize) {
        assert_eq!(TRACE.get().enters, TRACE.get().exits);
        assert!(self.registered.replace(false));
    }

    fn wake(&self, _: usize) {
        assert!(self.registered.get());
        assert_eq!(self.wake.replace(Some(TRACE.get())), None);
    }
}

fn wait_after_release<B: Backend>(on_read: u32)
where
    for<'a> B::Tx<'a, CELLS, READ_BOUND, WRITE_BOUND>: AttemptLog,
{
    let events = Events::default();
    let db = Stm::<B>::new().unwrap().with_waiters::<1, _>(&events);
    let mut reader = Context::<B>::new();
    let mut writer = Context::<B>::new();
    let p = policy();
    let pending = match wait_for_update::bind(&db).unwrap().poll(
        &mut reader,
        p,
        WaitPolicy::max_resubmissions(2),
    ) {
        WaitPoll::Pending(pending) => pending,
        WaitPoll::Ready(_) => panic!("expected retry"),
    };
    assert_eq!(pending.stats().attempts, 2);
    check(2 * on_read);
    once(
        fail::bind(&db, 1).unwrap().run(&mut writer, p),
        Err(Fault::Aborted(7)),
        on_read,
    );
    assert_eq!(events.wake.get(), None);
    once(update::bind(&db).unwrap().run(&mut writer, p), Ok(1), 1);
    assert_eq!(
        events.wake.get(),
        Some(Trace {
            enters: 1,
            exits: 1,
            invalid_order: false
        })
    );
    let WaitPoll::Ready(report) = pending.resume() else {
        panic!("missed wake")
    };
    assert_eq!(report.error, None);
    assert_eq!(report.last.unwrap().result, Ok(1));
    check(on_read);
    assert!(!events.registered.get());
    assert_eq!(db.into_values().value, 1);
}

fn suite<B: Backend>(on_read: u32)
where
    for<'a> B::Tx<'a, CELLS, READ_BOUND, WRITE_BOUND>: AttemptLog,
{
    body_exits::<B>(on_read);
    wait_after_release::<B>(on_read);
}

fn diagnostic_update<B: Backend>() -> (
    Report<u32>,
    Counters,
    Option<stm::spi::SpecializationDetails>,
) {
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    let report = update::bind(&db).unwrap().run(&mut cx, policy());
    assert_eq!(report.result, Ok(1));
    let details = cx.specialization_details();
    (report, cx.take_counters().unwrap(), details)
}

fn compare_diagnostics<B: Backend>()
where
    Controlled<B, Port>: Backend,
{
    assert_eq!(B::ID, Controlled::<B, Port>::ID);
    let baseline = diagnostic_update::<B>();
    check(0);
    assert_eq!(diagnostic_update::<Controlled<B, Port>>(), baseline);
    check(1);
}

macro_rules! versioned {
    () => {
        suite::<Controlled<SsStm, Port>>(0);
        suite::<Controlled<Tl2, Port>>(0);
        suite::<Controlled<Norec, Port>>(0);
        suite::<Controlled<Dctl, Port>>(0);
        suite::<Controlled<Dcotl, Port>>(0);
        suite::<Controlled<Multiverse, Port>>(0);
        suite::<Controlled<TwoPlsfNoWait, Port>>(1);
        compare_diagnostics::<SsStmWithCounters>();
        compare_diagnostics::<Tl2WithCounters>();
        compare_diagnostics::<NorecWithCounters>();
        compare_diagnostics::<DctlWithCounters>();
        compare_diagnostics::<DcotlWithCounters>();
        compare_diagnostics::<MultiverseWithCounters>();
        compare_diagnostics::<TwoPlsfNoWaitWithCounters>();
    };
}

#[test]
fn generated_exits_and_notifications() {
    use stm_backends::*;
    suite::<Controlled<GlobalLock, Port>>(1);
    versioned!();
}

#[cfg(feature = "version32")]
#[test]
fn generated_exits_and_notifications_32() {
    use stm_backends::v32::*;
    versioned!();
}

// A new DCTL writer cannot blindly overwrite a peer at the same version.
// Its first rejection advances the clock even on the last allowed attempt.
fn conflict<B: Backend>(limit: u32, controlled: bool) -> (Report<u32>, Counters) {
    let db = Stm::<B>::new().unwrap();
    let mut first = Context::<B>::new();
    let mut second = Context::<B>::new();
    let put = |n| put::bind(&db, n).unwrap();
    once(put(7).run(&mut first, policy()), Ok(7), controlled.into());
    let report = put(9).run(&mut second, Policy::max_attempts(limit).unwrap());
    check(if controlled { limit } else { 0 });
    assert_eq!((report.attempts, report.conflicts), (limit, 1));
    let counters = second.take_counters().unwrap();
    if limit == 1 {
        assert_eq!(
            report.result,
            Err(Failure::RetryLimit {
                last: ConflictReason::WriteLock
            })
        );
        once(
            total::bind(&db).unwrap().run(&mut second, policy()),
            Ok(7),
            0,
        );
        once(put(9).run(&mut second, policy()), Ok(9), controlled.into());
    } else {
        assert_eq!(report.result, Ok(9));
    }
    assert_eq!(db.into_values().value, 9);
    (report, counters)
}

#[test]
fn final_conflict_and_retry_match_uncontrolled_diagnostics() {
    use stm_backends::DctlWithCounters;
    for limit in [1, 2] {
        assert_eq!(
            conflict::<DctlWithCounters>(limit, false),
            conflict::<Controlled<DctlWithCounters, Port>>(limit, true)
        );
        #[cfg(feature = "version32")]
        {
            use stm_backends::v32::DctlWithCounters;
            assert_eq!(
                conflict::<DctlWithCounters>(limit, false),
                conflict::<Controlled<DctlWithCounters, Port>>(limit, true)
            );
        }
    }
}
