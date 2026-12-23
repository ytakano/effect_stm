//! Poll generated futures directly to control scheduling and Waker replacement.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;

use std::{
    cell::{Cell, OnceCell},
    pin::{Pin, pin},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    task::{Context, Poll, Wake, Waker},
};
use stm::{
    AttemptLog, Backend, Fault, Policy, WaitError, WaitPolicy,
    containers::Failure,
    spi::{WaitInterrupt, WaitPort, WakerPort},
};
use stm_backends::GlobalLock;
use stm_host::HostWaitPort;

#[derive(Default)]
struct Counter(AtomicUsize);

impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, SeqCst);
    }
}

fn poll<F: Future>(task: Pin<&mut F>, counter: &Arc<Counter>) -> Poll<F::Output> {
    task.poll(&mut Context::from_waker(&counter.clone().into()))
}

fn ready<T>(result: Poll<T>) -> T {
    match result {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("unexpected suspension"),
    }
}

fn policy() -> Policy {
    Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

const WAIT: WaitPolicy = WaitPolicy::max_resubmissions(2);

stm::stm_module! {
    pub mod jobs {
        pub shared { marker: u32 = 0, q: Queue<u32, 1>, noise: u32 = 0 }
        pub transaction take() -> u32 {
            write(marker, read(marker) + 1);
            if q.len() == 0 { retry(); }
            q.pop_front()
        }
        pub transaction put(x: u32) -> u32 {
            q.push_back(x);
            q.len()
        }
        pub transaction observe() -> u32 { read(marker) }
        pub transaction touch() -> u32 { write(noise, read(noise) + 1); 0 }
        pub transaction select_queue() -> u32 { write(marker, 1); 1 }
        pub transaction watch_selected() -> u32 {
            if read(marker) == 0 {
                check(read(noise) != 0);
                return read(noise);
            }
            check(q.len() != 0);
            q.peek_front()
        }
    }
}

fn queue<B: Backend>()
where
    for<'a> B::Tx<'a, { jobs::CELLS }, { jobs::READ_BOUND }, { jobs::WRITE_BOUND }>: AttemptLog,
{
    let port = HostWaitPort::new();
    let db = jobs::Stm::<B>::new().unwrap().with_waiters::<1, _>(&port);
    let mut cx = jobs::Context::<B>::new();
    let first = Arc::default();
    let second = Arc::default();
    // Dropping an unpolled writer must leave the queue empty.
    drop(
        jobs::put::bind(&db, 77)
            .unwrap()
            .run_async(&mut cx, policy(), WAIT),
    );
    {
        let mut task = pin!(
            jobs::take::bind(&db)
                .unwrap()
                .run_async(&mut cx, policy(), WAIT)
        );
        assert!(port.ticket(0).is_none());
        assert!(poll(task.as_mut(), &first).is_pending());
        assert!(port.ticket(0).is_some());
        assert!(poll(task.as_mut(), &second).is_pending());
        assert_eq!(Arc::strong_count(&first), 1);
        let mut other = jobs::Context::<B>::new();
        assert_eq!(
            jobs::touch::bind(&db)
                .unwrap()
                .run(&mut other, policy())
                .result,
            Ok(0)
        );
        assert_eq!(second.0.load(SeqCst), 0);
        assert_eq!(
            jobs::put::bind(&db, 42)
                .unwrap()
                .run(&mut other, policy())
                .result,
            Ok(1)
        );
        assert_eq!(first.0.load(SeqCst), 0);
        assert_eq!(second.0.load(SeqCst), 1);
        let report = ready(poll(task.as_mut(), &second));
        assert_eq!(report.error, None);
        assert_eq!(report.last.unwrap().result, Ok(42));
        let s = report.stats;
        assert_eq!(
            (s.attempts - s.conflicts, s.retries, s.resubmissions),
            (3, 2, 2)
        );
        assert_eq!((s.suspensions, s.wakes, s.spurious), (2, 2, 1));
        // Completion must release the slot even before dropping the future.
        assert!(port.ticket(0).is_none());
        assert_eq!(Arc::strong_count(&second), 1);
    }
    assert_eq!(
        jobs::observe::bind(&db)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(1)
    );
    let values = db.into_values();
    assert_eq!(values.marker, 1);
    assert!(values.q().eq([]));
}

#[test]
fn spurious_poll_replaces_target_without_resubmission_then_commits_once() {
    backends::for_backends!(B => queue::<B>());
}

#[test]
fn pending_drop_releases_scratch_and_delayed_tickets_cannot_interrupt_reuse() {
    fn require_send(_: &impl Send) {}
    let port = HostWaitPort::new();
    let db = jobs::Stm::<GlobalLock>::new()
        .unwrap()
        .with_waiters::<1, _>(&port);
    let take = || jobs::take::bind(&db).unwrap();
    let mut cx = jobs::Context::<GlobalLock>::new();
    let counter = Arc::default();
    let stale = {
        let mut task = pin!(jobs::watch_selected::bind(&db).unwrap().run_async(
            &mut cx,
            policy(),
            WAIT
        ));
        require_send(&task);
        assert!(poll(task.as_mut(), &counter).is_pending());
        port.ticket(0).unwrap()
    };
    assert!(port.ticket(0).is_none());
    assert_eq!(Arc::strong_count(&counter), 1);

    for error in [WaitError::Cancelled, WaitError::TimedOut] {
        let mut task = pin!(take().run_async(&mut cx, policy(), WAIT));
        assert!(poll(task.as_mut(), &counter).is_pending());
        let ticket = port.ticket(0).unwrap();
        assert!(!stale.cancel() && !stale.timeout());
        // The dropped future depended on noise, the replacement does not.
        let previous = counter.0.load(SeqCst);
        let mut writer = jobs::Context::<GlobalLock>::new();
        assert_eq!(
            jobs::touch::bind(&db)
                .unwrap()
                .run(&mut writer, policy())
                .result,
            Ok(0)
        );
        assert_eq!(counter.0.load(SeqCst), previous);
        // A delayed notification can still wake the new Waker, but it
        // cannot clear the new registration bit.
        port.wake(0);
        assert!(poll(task.as_mut(), &counter).is_pending());
        let before = counter.0.load(SeqCst);
        if error == WaitError::Cancelled {
            assert!(ticket.cancel() && !ticket.timeout());
        } else {
            assert!(ticket.timeout() && !ticket.cancel());
        }
        assert_eq!(counter.0.load(SeqCst), before + 1);
        let report = ready(poll(task.as_mut(), &counter));
        assert_eq!(report.error, Some(error));
        assert_eq!(
            report.last.unwrap().result,
            Err(Failure::Stm(Fault::WouldBlock))
        );
        assert_eq!(report.stats.attempts, 2);
        assert_eq!(report.stats.spurious, 1);
        assert!(port.ticket(0).is_none());
        assert_eq!(Arc::strong_count(&counter), 1);
    }
    assert_eq!(
        jobs::observe::bind(&db)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(0)
    );
}

// Run peer operations at deterministic scheduler boundaries. The hook only
// holds weak references to the store and port, avoiding ownership cycles.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Stage {
    Installing,
    Checking,
    Waking,
}

#[derive(Default)]
struct State {
    host: HostWaitPort<1>,
    hook: OnceCell<Box<dyn Fn(Stage)>>,
}

#[derive(Clone, Default)]
struct Scripted(Rc<State>);

impl Scripted {
    fn hit(&self, stage: Stage) {
        self.0.hook.get().unwrap()(stage);
    }
}

impl WaitPort<1> for Scripted {
    fn storage(&self) -> stm::spi::WaitStorageRef<'_> {
        self.0.host.storage()
    }
    fn register(&self, slot: usize) {
        self.0.host.register(slot);
    }
    fn unregister(&self, slot: usize) {
        self.0.host.unregister(slot);
    }
    fn wake(&self, slot: usize) {
        self.hit(Stage::Waking);
        self.0.host.wake(slot);
    }
    fn interruption(&self, slot: usize) -> Option<WaitInterrupt> {
        self.hit(Stage::Checking);
        self.0.host.interruption(slot)
    }
}

impl WakerPort<1> for Scripted {
    fn register_waker(&self, slot: usize, waker: &Waker) {
        self.hit(Stage::Installing);
        self.0.host.register_waker(slot, waker);
    }
}

fn switch<B: Backend + 'static>()
where
    for<'a> B::Tx<'a, { jobs::CELLS }, { jobs::READ_BOUND }, { jobs::WRITE_BOUND }>: AttemptLog,
{
    use jobs::*;
    // Change the selector before the first arm or after the first Pending.
    for publish_on in [1, 2] {
        let port = Scripted::default();
        let db = Rc::new(Stm::<B>::new().unwrap().with_waiters(port.clone()));
        let weak = Rc::downgrade(&db);
        let calls = Cell::new(0);
        let hook = move |stage| {
            if stage != Stage::Installing {
                return;
            }
            calls.set(calls.get() + 1);
            if calls.get() == publish_on {
                let db = weak.upgrade().unwrap();
                let mut writer = Context::<B>::new();
                assert_eq!(
                    select_queue::bind(&db)
                        .unwrap()
                        .run(&mut writer, policy())
                        .result,
                    Ok(1)
                );
            }
        };
        assert!(port.0.hook.set(Box::new(hook)).is_ok());
        let mut cx = Context::<B>::new();
        let mut writer = Context::<B>::new();
        let limit = publish_on + 1;
        let mut task = pin!(watch_selected::bind(&db).unwrap().run_async(
            &mut cx,
            policy(),
            WaitPolicy::max_resubmissions(limit),
        ));
        let first = Arc::default();
        assert!(poll(task.as_mut(), &first).is_pending());
        let second = Arc::default();
        assert!(poll(task.as_mut(), &second).is_pending());
        assert_eq!(first.0.load(SeqCst), (publish_on - 1) as usize);
        assert_eq!(Arc::strong_count(&first), 1);
        assert_eq!(
            touch::bind(&db).unwrap().run(&mut writer, policy()).result,
            Ok(0)
        );
        assert_eq!(second.0.load(SeqCst), 0);
        assert_eq!(
            put::bind(&db, 99)
                .unwrap()
                .run(&mut writer, policy())
                .result,
            Ok(1)
        );
        assert_eq!(second.0.load(SeqCst), 1);
        let report = ready(poll(task.as_mut(), &second));
        assert_eq!(report.error, None);
        assert_eq!(report.stats.resubmissions, limit);
        assert_eq!(report.stats.spurious, u64::from(publish_on == 1));
        assert_eq!(report.last.unwrap().result, Ok(99));
        assert!(port.0.host.ticket(0).is_none());
    }
}

#[test]
fn a_selector_change_replaces_the_initial_or_previously_published_read_set() {
    backends::for_backends!(B => switch::<B>());
}

#[test]
fn update_before_first_arm_or_during_replacement_and_late_cancel_after_commit() {
    for publish_on in [1, 2] {
        let port = Scripted::default();
        let db = Rc::new(
            jobs::Stm::<GlobalLock>::new()
                .unwrap()
                .with_waiters::<1, _>(port.clone()),
        );
        let weak = Rc::downgrade(&db);
        let state = Rc::downgrade(&port.0);
        let calls = Cell::new(0);
        let cancelled = Rc::new(Cell::new(false));
        let late = cancelled.clone();
        let hook = move |stage| {
            let db = weak.upgrade().unwrap();
            let mut other = jobs::Context::<GlobalLock>::new();
            if stage == Stage::Installing {
                calls.set(calls.get() + 1);
                if calls.get() == publish_on {
                    assert_eq!(
                        jobs::put::bind(&db, 99)
                            .unwrap()
                            .run(&mut other, policy())
                            .result,
                        Ok(1)
                    );
                }
            } else if stage == Stage::Waking {
                // Running another request here also checks GlobalLock release.
                let marker = jobs::observe::bind(&db)
                    .unwrap()
                    .run(&mut other, policy())
                    .result
                    .unwrap();
                if marker == 1 {
                    late.set(state.upgrade().unwrap().host.ticket(0).unwrap().cancel());
                }
            }
        };
        assert!(port.0.hook.set(Box::new(hook)).is_ok());
        let mut cx = jobs::Context::<GlobalLock>::new();
        let mut task = pin!(
            jobs::take::bind(&db)
                .unwrap()
                .run_async(&mut cx, policy(), WAIT)
        );
        let old = Arc::default();
        if publish_on == 2 {
            assert!(poll(task.as_mut(), &old).is_pending());
        }
        let report = ready(poll(task.as_mut(), &Arc::default()));
        assert_eq!(old.0.load(SeqCst), publish_on - 1);
        assert!(cancelled.get());
        assert_eq!(report.error, None);
        assert_eq!(report.last.unwrap().result, Ok(99));
        assert_eq!(report.stats.resubmissions as usize, publish_on);
        assert!(port.0.host.ticket(0).is_none());
    }
}

#[test]
fn sustained_notifications_defer_to_the_next_poll_and_respect_the_limit() {
    let port = Scripted::default();
    let db = Rc::new(
        jobs::Stm::<GlobalLock>::new()
            .unwrap()
            .with_waiters::<1, _>(port.clone()),
    );
    let weak = Rc::downgrade(&db);
    let hook = move |stage| {
        if stage == Stage::Checking {
            let db = weak.upgrade().unwrap();
            let update = jobs::touch::bind(&db)
                .unwrap()
                .run(&mut jobs::Context::<GlobalLock>::new(), policy());
            assert_eq!(update.result, Ok(0));
        }
    };
    assert!(port.0.hook.set(Box::new(hook)).is_ok());
    let mut cx = jobs::Context::<GlobalLock>::new();
    let wait = WaitPolicy::max_resubmissions(3);
    let mut task = pin!(
        jobs::take::bind(&db)
            .unwrap()
            .run_async(&mut cx, policy(), wait)
    );
    let counter = Arc::default();
    for i in 1..=2 {
        assert!(poll(task.as_mut(), &counter).is_pending());
        // One notification from the writer and one explicit self-wake.
        assert_eq!(counter.0.load(SeqCst), 2 * i);
    }
    let report = ready(poll(task.as_mut(), &counter));
    assert_eq!(report.error, Some(WaitError::ResubmissionLimit));
    let s = report.stats;
    assert_eq!((s.attempts, s.retries, s.resubmissions), (4, 4, 3));
    assert_eq!((s.suspensions, s.wakes, s.spurious), (2, 2, 0));
    assert!(port.0.host.ticket(0).is_none());
}

macro_rules! pool_module {
    ($module:ident, $kind:ident, $($n:tt),+) => {
        stm::stm_module! {
            pub mod $module {
                pub layout One { nodes: $kind<$($n,)+ u32, FreeList> }
                pub transaction take(p: $kind<$($n,)+ u32>) -> u32 {
                    let a = read(p.root);
                    if is_null(a) { retry(); }
                    read(p[a])
                }
                pub transaction put(p: $kind<$($n,)+ u32>) -> u32 {
                    let a = alloc(p);
                    write(p[a], 31);
                    write(p.root, a);
                    1
                }
            }
        }
    };
}

pool_module!(fixed, Pool, 1);
pool_module!(segmented, SegmentedPool, 1, 1);

#[test]
fn explicit_handles_use_the_same_wake_protocol_on_fixed_and_segmented_stores() {
    macro_rules! exercise {
        ($pool:ident, $layout:expr) => {{
            use $pool::*;
            let port = HostWaitPort::new();
            let db = Stm::<GlobalLock>::with_layout($layout)
                .unwrap()
                .with_waiters::<1, _>(&port);
            let mut cx = Context::<GlobalLock, 24, 24>::new();
            let mut other = Context::<GlobalLock, 24, 24>::new();
            let counter = Arc::default();
            let mut task = pin!(take::bind_wait(&db, db.nodes()).unwrap().run_async(
                &mut cx,
                policy(),
                WAIT
            ));
            assert!(poll(task.as_mut(), &counter).is_pending());
            assert_eq!(
                put::bind_wait(&db, db.nodes())
                    .unwrap()
                    .run(&mut other, policy())
                    .result,
                Ok(1)
            );
            assert_eq!(counter.0.load(SeqCst), 1);
            let report = ready(poll(task.as_mut(), &counter));
            assert_eq!(report.error, None);
            assert_eq!(report.last.unwrap().result, Ok(31));
            assert!(port.ticket(0).is_none());
        }};
    }
    exercise!(fixed, fixed::One::empty());
    exercise!(
        segmented,
        stm_host::segmented(segmented::One::new().initial_segments(1))
    );
}
