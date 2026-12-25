//! Waiting is a property of the entire attempt, including both alternatives.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;
#[path = "or_else/logged.rs"]
mod logged;

use std::{
    cell::Cell,
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    task::{Context as TaskContext, Poll, Wake},
    thread,
    time::{Duration, Instant},
};
use stm::{
    Fault, Policy, WaitError, WaitPolicy, WaitPoll, WaitStats,
    containers::Failure,
    spi::{ParkPort, WaitInterrupt, WaitPort},
};
use stm_backends::model::{Global, Observer, Step};
use stm_host::{Host, HostWaitPort};

const WAIT: WaitPolicy = WaitPolicy::max_resubmissions(2);

fn policy() -> Policy {
    Policy::max_attempts(4)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

macro_rules! pending {
    ($poll:expr) => {
        match $poll {
            WaitPoll::Pending(handle) => handle,
            WaitPoll::Ready(report) => panic!("unexpected completion: {report:?}"),
        }
    };
}

macro_rules! ready {
    ($poll:expr) => {
        match $poll {
            WaitPoll::Ready(report) => report,
            WaitPoll::Pending(_) => panic!("unexpected suspension"),
        }
    };
}

#[path = "or_else_wait/growth.rs"]
mod growth;

stm::stm_module! {
    pub mod deps {
        pub shared { prefix: u32 = 0, left: u32 = 0, right: u32 = 0, noise: u32 = 0 }
        pub transaction block(p: bool, l: bool, r: bool, duplicate: bool) -> u32 {
            if p { read(prefix); }
            or_else({
                if l { read(left); }
                write(prefix, 7);
                read(prefix);
                retry();
            }, {
                if r { read(right); }
                if duplicate { read(left); }
                write(prefix, 8);
                read(prefix);
                retry();
            })
        }
        pub transaction discard() -> u32 {
            or_else({
                write(left, 99);
                retry();
            }, {
                write(noise, read(noise) + 1);
                read(noise)
            })
        }
        pub transaction touch(slot: u32) -> u32 {
            if slot == 0 { write(prefix, 0); }
            if slot == 1 { write(left, 0); }
            if slot == 2 { write(right, 0); }
            slot
        }
    }
}

#[test]
fn abort_keeps_the_union_of_observations_and_discards_both_write_sets() {
    use deps::*;
    use logged::{Event, Logged};
    let port = HostWaitPort::new();
    let db = Stm::<Logged>::new().unwrap().with_waiters::<1, _>(&port);
    let mut cx = Context::<Logged>::new();
    for (p, l, r, duplicate, slots) in [
        (true, true, true, false, &[0, 1, 2][..]),
        (true, false, false, false, &[0]),
        (false, true, false, false, &[1]),
        (false, false, true, false, &[2]),
        (false, true, false, true, &[1]),
        (false, false, false, false, &[]),
    ] {
        let (poll, trace) = logged::capture(|| {
            block::bind(&db, p, l, r, duplicate)
                .unwrap()
                .poll(&mut cx, policy(), WAIT)
        });
        let report = if slots.is_empty() {
            let report = ready!(poll);
            assert_eq!(report.error, Some(WaitError::EmptyReadSet));
            report
        } else {
            let pending = pending!(poll);
            assert!(pending.registration().is_armed().unwrap());
            let report = pending.cancel();
            assert_eq!(report.error, Some(WaitError::Cancelled));
            report
        };
        let requests = if slots.is_empty() { 1 } else { 2 };
        assert_eq!(report.stats.attempts, requests);
        assert_eq!(report.stats.retries, requests);
        assert_eq!(report.stats.resubmissions, requests as u32 - 1);
        assert_eq!(
            report.last.unwrap().result,
            Err(Failure::Stm(Fault::WouldBlock))
        );
        assert!(port.ticket(0).is_none());
        let ends: Vec<_> = trace
            .into_iter()
            .filter(|e| matches!(e, Event::Begin | Event::Abort(..) | Event::Commit(..)))
            .collect();
        let expected = [Event::Begin, Event::Abort(slots.to_vec(), 0)];
        assert_eq!(ends.len(), 2 * requests as usize);
        for request in ends.as_chunks::<2>().0 {
            assert_eq!(request, &expected);
        }
    }

    // Only the new right-side cell needs a second slot.
    let mut small = Context::<Logged, 1, 1>::new();
    let block = |distinct| block::bind(&db, false, true, distinct, !distinct).unwrap();
    let full = ready!(block(true).poll(&mut small, policy(), WAIT));
    assert_eq!(full.error, None);
    assert_eq!(
        full.last.unwrap().result,
        Err(Failure::Stm(Fault::ReadFull))
    );
    assert_eq!(
        full.stats,
        WaitStats {
            attempts: 1,
            ..WaitStats::default()
        }
    );
    drop(pending!(block(false).poll(&mut small, policy(), WAIT)));
    assert_eq!(db.into_values().prefix, 0);
}

#[test]
fn only_shared_reads_in_the_prefix_and_both_branches_match_committed_writes() {
    use deps::*;
    backends::for_backends!(B => {
        let port = HostWaitPort::<1>::new();
        let db = Stm::<B>::new().unwrap().with_waiters(&port);
        assert_eq!(db.wait_buckets(), 4);
        let mut cx = Context::<B>::new();
        let mut writer = Context::<B>::new();
        let empty = ready!(block::bind(&db, false, false, false, false)
            .unwrap().poll(&mut cx, policy(), WAIT));
        assert_eq!(empty.error, Some(WaitError::EmptyReadSet));
        assert!(port.ticket(0).is_none());
        for slot in 0..3 {
            let handle = pending!(block::bind(&db, true, true, true, false)
                .unwrap().poll(&mut cx, policy(), WAIT));
            // A real commit writes noise, but its left-side write was rolled back.
            let discarded = discard::bind(&db).unwrap().run_metered(&mut writer, policy());
            assert_eq!(discarded.result, Ok(slot + 1));
            assert_eq!(handle.registration().is_armed(), Ok(true));
            let update = touch::bind(&db, slot).unwrap().run(&mut writer, policy());
            assert_eq!(update.result, Ok(slot));
            assert_eq!(handle.registration().is_armed(), Ok(false));
            let report = ready!(handle.resume());
            assert_eq!(report.error, Some(WaitError::ResubmissionLimit));
            assert_eq!(report.last.unwrap().result, Err(Failure::Stm(Fault::WouldBlock)));
            assert_eq!((report.stats.retries, report.stats.resubmissions), (3, 2));
            assert!(port.ticket(0).is_none());
        }
        // Reuse the same slot without reading prefix before its pending writes.
        let handle = pending!(block::bind(&db, false, true, true, false)
            .unwrap().poll(&mut cx, policy(), WAIT));
        assert_eq!(touch::bind(&db, 0).unwrap().run(&mut writer, policy()).result, Ok(0));
        assert_eq!(handle.registration().is_armed(), Ok(true));
        assert_eq!(handle.cancel().error, Some(WaitError::Cancelled));
        let values = db.into_values();
        assert_eq!((values.prefix, values.left, values.right, values.noise), (0, 0, 0, 3));
    });
}

macro_rules! queues {
    ($name:ident, $($attrs:tt)*) => {
        stm::stm_module! {
            pub mod $name {
                pub shared {
                    taken: u32 = 0,
                    noise: u32 = 0,
                    $($attrs)* urgent: Queue<u32, 1>,
                    $($attrs)* normal: Queue<u32, 1>,
                }
                pub transaction take() -> u32 {
                    write(taken, read(taken) + 1);
                    or_else({
                        check(urgent.len() != 0);
                        urgent.pop_front()
                    }, {
                        check(normal.len() != 0);
                        normal.pop_front()
                    })
                }
                pub transaction put(left: bool) -> u32 {
                    if left { urgent.push_back(11); return 11; }
                    normal.push_back(22);
                    22
                }
                pub transaction readonly() -> u32 {
                    or_else({ write(taken, 99); retry(); }, { read(taken) })
                }
                pub transaction unrelated() -> u32 { write(noise, 1); 1 }
            }
        }
    };
}
queues!(fixed,);
queues!(segmented, #[growable(initial = 1)]);

macro_rules! each_store {
    (|$db:ident,$cx:ident,$writer:ident,$port:ident| $body:block) => {
        backends::for_backends!(B => each_store!(B, |$db, $cx, $writer, $port| $body))
    };
    ($backend:ty, |$db:ident,$cx:ident,$writer:ident,$port:ident| $body:block) => {{
        macro_rules! check_store {
            ($module:ident, $init:expr, $buckets:expr) => {{
                use $module::*;
                let $db = ($init).with_waiters::<1, _>(&$port);
                assert_eq!($db.wait_buckets(), $buckets);
                let mut $cx = Context::<$backend>::new();
                let mut $writer = Context::<$backend>::new();
                $body
            }};
        }
        check_store!(fixed, fixed::Stm::<$backend>::new().unwrap(), fixed::CELLS.next_power_of_two());
        check_store!(segmented, {
            let builder = segmented::Stm::<$backend>::hosted(Host);
            let bytes = builder.maximum_bytes().unwrap();
            builder.budget(bytes).new().unwrap()
        }, 0);
    }};
}

fn check_stats(s: WaitStats, retried: u32, parked: u64) {
    // A fresh DCTL/DCOTL reader may conflict on a peer's same-tick update.
    assert_eq!(
        s,
        WaitStats {
            attempts: 1 + u64::from(retried) + s.conflicts,
            conflicts: s.conflicts,
            retries: u64::from(retried),
            resubmissions: retried,
            suspensions: parked,
            wakes: parked,
            ..WaitStats::default()
        }
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    BeforeArm,
    AfterArm,
    BeforePark,
    Parked,
}

const TIMEOUT: Duration = Duration::from_secs(10);

struct Gate {
    port: HostWaitPort<1>,
    stage: Stage,
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
    registered: AtomicUsize,
    checks: AtomicUsize,
    wakes: AtomicUsize,
}

impl Gate {
    fn pause(&self, stage: Stage) {
        if stage == self.stage {
            self.entered.send(()).unwrap();
            self.release.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
        }
    }
}

impl WaitPort<1> for Gate {
    fn storage(&self) -> stm::spi::WaitStorageRef<'_> {
        self.port.storage()
    }
    fn register(&self, slot: usize) {
        assert_eq!(self.registered.fetch_add(1, SeqCst), 0);
        self.pause(Stage::BeforeArm);
        self.port.register(slot);
    }
    fn interruption(&self, slot: usize) -> Option<WaitInterrupt> {
        // The first status check follows arming, before the second request.
        if self.checks.fetch_add(1, SeqCst) == 0 {
            self.pause(Stage::AfterArm);
        }
        self.port.interruption(slot)
    }
    fn wake(&self, slot: usize) {
        self.wakes.fetch_add(1, SeqCst);
        self.port.wake(slot);
    }
    fn unregister(&self, slot: usize) {
        self.port.unregister(slot);
    }
}

impl ParkPort<1> for Gate {
    fn park_if_armed(&self, slot: usize, armed: impl Fn() -> bool) -> Result<(), WaitInterrupt> {
        self.pause(Stage::BeforePark);
        let signaled = Cell::new(false);
        loop {
            self.port.park_if_armed(slot, || {
                let bit = armed();
                if self.stage == Stage::Parked && bit && !signaled.replace(true) {
                    // The port holds its mutex until Condvar::wait releases it.
                    // The producer cannot deliver the wake before the handoff.
                    self.entered.send(()).unwrap();
                }
                bit
            })?;
            // Absorb spurious returns without releasing another producer.
            if !armed() {
                return Ok(());
            }
        }
    }
}

#[test]
fn a_single_update_on_either_side_survives_each_registration_and_park_boundary() {
    use Stage::*;
    for stage in [BeforeArm, AfterArm, BeforePark, Parked] {
        for left in [false, true] {
            let (entered, ready) = mpsc::channel();
            let (go, release) = mpsc::channel();
            let port = Gate {
                port: HostWaitPort::with_timeout(TIMEOUT),
                stage,
                entered,
                release: Mutex::new(release),
                registered: AtomicUsize::new(0),
                checks: AtomicUsize::new(0),
                wakes: AtomicUsize::new(0),
            };
            each_store!(|db, cx, writer, port| {
                let started = Instant::now();
                let report = thread::scope(|scope| {
                    let task =
                        scope.spawn(|| take::bind(&db).unwrap().run_wait(&mut cx, policy(), WAIT));
                    ready.recv_timeout(TIMEOUT).unwrap();
                    if stage == BeforePark && db.wait_buckets() != 0 {
                        let update = unrelated::bind(&db).unwrap().run(&mut writer, policy());
                        assert_eq!(update.result, Ok(1));
                        assert_eq!(port.wakes.load(SeqCst), 0);
                    }
                    let result = put::bind(&db, left).unwrap().run(&mut writer, policy());
                    if stage != Parked {
                        go.send(()).unwrap();
                    }
                    assert_eq!(result.result, Ok(if left { 11 } else { 22 }));
                    task.join().unwrap()
                });
                // If only the bit was cleared, the host timeout can also
                // return success. Require actual delivery before the deadline.
                assert!(started.elapsed() < TIMEOUT);
                assert_eq!(report.error, None);
                assert_eq!(
                    report.stats.conflicts,
                    u64::from(report.last.as_ref().unwrap().conflicts)
                );
                assert_eq!(report.last.unwrap().result, Ok(if left { 11 } else { 22 }));
                let parked = matches!(stage, BeforePark | Parked);
                // After parking the waiter rearms, so both the producer
                // and the successful consumer commit notify the live slot.
                assert_eq!(port.wakes.swap(0, SeqCst), 1 + usize::from(parked));
                check_stats(report.stats, 1 + u32::from(parked), u64::from(parked));
                assert!(port.port.ticket(0).is_none());
                assert_eq!(port.registered.swap(0, SeqCst), 1);
                port.checks.store(0, SeqCst);
                assert_eq!(
                    readonly::bind(&db).unwrap().run(&mut cx, policy()).result,
                    Ok(1)
                );
            });
        }
    }
}

struct AbortGate {
    first: bool,
    entered: mpsc::SyncSender<()>,
    release: mpsc::Receiver<()>,
}

thread_local! {
    static ABORT: Cell<Option<AbortGate>> = const { Cell::new(None) };
}

struct SecondAbort;

impl Observer for SecondAbort {
    fn step(step: Step) {
        // Neither empty attempt publishes writes. Each Store(0) is the
        // global unlock, observed after release and before abort returns.
        if step == Step::Store(0)
            && let Some(mut gate) = ABORT.take()
        {
            if gate.first {
                gate.first = false;
            } else if gate.entered.try_send(()).is_ok()
                && gate.release.recv_timeout(TIMEOUT).is_ok()
            {
                return;
            }
            // Report a missed rendezvous outside the cleanup hook.
            ABORT.set(Some(gate));
        }
    }
}

#[test]
fn notification_during_the_second_abort_resubmits_without_parking() {
    let port = HostWaitPort::new();
    for left in [false, true] {
        each_store!(Global<SecondAbort>, |db, cx, writer, port| {
            let (entered, ready) = mpsc::sync_channel(1);
            let (go, release) = mpsc::sync_channel(1);
            let put = put::bind(&db, left).unwrap();
            let expected = if left { 11 } else { 22 };
            let report = thread::scope(|scope| {
                let producer = scope.spawn(move || {
                    ready.recv_timeout(TIMEOUT).unwrap();
                    let result = put.run(&mut writer, policy()).result;
                    go.try_send(()).unwrap();
                    result
                });
                ABORT.set(Some(AbortGate {
                    first: true,
                    entered,
                    release,
                }));
                let poll = take::bind(&db).unwrap().poll(&mut cx, policy(), WAIT);
                assert!(ABORT.take().is_none());
                assert_eq!(producer.join().unwrap(), Ok(expected));
                ready!(poll)
            });
            assert_eq!(report.error, None);
            assert_eq!(report.last.unwrap().result, Ok(expected));
            assert_eq!(report.stats.conflicts, 0);
            check_stats(report.stats, 2, 0);
            assert!(port.ticket(0).is_none());
            assert_eq!(
                readonly::bind(&db).unwrap().run(&mut cx, policy()).result,
                Ok(1)
            );
        });
    }
}

#[derive(Default)]
struct Wakes(AtomicUsize);
impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, SeqCst);
    }
}

#[test]
fn a_discarded_write_cannot_wake_a_waiter_and_resumption_always_starts_on_the_left() {
    let port = HostWaitPort::new();
    each_store!(|db, cx, writer, port| {
        let take = || take::bind(&db).unwrap();
        let first = pending!(take().poll(&mut cx, policy(), WAIT));
        assert_eq!(first.cancel().error, Some(WaitError::Cancelled));
        let wakes = Arc::new(Wakes::default());
        let waker = wakes.clone().into();
        let mut task = TaskContext::from_waker(&waker);
        {
            let mut f = pin!(take().run_async(&mut cx, policy(), WAIT));
            assert!(f.as_mut().poll(&mut task).is_pending());
            assert!(port.ticket(0).is_some());
            assert_eq!(
                readonly::bind(&db)
                    .unwrap()
                    .run_metered(&mut writer, policy())
                    .result,
                Ok(0)
            );
            assert_eq!(wakes.0.load(SeqCst), 0);
            for left in [false, true] {
                put::bind(&db, left)
                    .unwrap()
                    .run(&mut writer, policy())
                    .result
                    .unwrap();
                assert_eq!(wakes.0.load(SeqCst), 1);
            }
            let Poll::Ready(report) = f.as_mut().poll(&mut task) else {
                panic!("lost wake")
            };
            assert_eq!(report.error, None);
            assert_eq!(
                report.stats.conflicts,
                u64::from(report.last.as_ref().unwrap().conflicts)
            );
            assert_eq!(report.last.unwrap().result, Ok(11));
            check_stats(report.stats, 2, 1);
            assert!(port.ticket(0).is_none());
        }
        assert_eq!(take().run(&mut cx, policy()).result, Ok(22));
        assert_eq!(
            readonly::bind(&db).unwrap().run(&mut cx, policy()).result,
            Ok(2)
        );
    });
}

#[cfg(feature = "version-groups")]
#[path = "support/version_groups.rs"]
mod version_groups;

#[cfg(feature = "version-groups")]
#[test]
fn grouped_waits_match_logical_slots_in_both_branches() {
    use deps::*;
    use version_groups::Grouped;
    let port = HostWaitPort::<1>::new();
    let db = Stm::<Grouped>::new().unwrap().with_waiters(&port);
    assert_eq!(db.wait_buckets(), 4);
    let mut cx = Context::<Grouped>::new();
    let mut writer = Context::<Grouped>::new();
    for slot in [1, 2] {
        let call = block::bind(&db, false, true, true, false).unwrap();
        let handle = pending!(call.poll(&mut cx, policy(), WAIT));
        let touch = |i| touch::bind(&db, i).unwrap();
        // Prefix and noise share versions with left and right, respectively.
        assert_eq!(touch(0).run(&mut writer, policy()).result, Ok(0));
        assert_eq!(
            discard::bind(&db)
                .unwrap()
                .run(&mut writer, policy())
                .result,
            Ok(slot)
        );
        assert_eq!(handle.registration().is_armed(), Ok(true));
        assert_eq!(touch(slot).run(&mut writer, policy()).result, Ok(slot));
        assert_eq!(handle.registration().is_armed(), Ok(false));
        let report = ready!(handle.resume());
        assert_eq!(report.error, Some(WaitError::ResubmissionLimit));
        assert_eq!(
            report.last.unwrap().result,
            Err(Failure::Stm(Fault::WouldBlock))
        );
        assert!(port.ticket(0).is_none());
    }
    let v = db.into_values();
    assert_eq!((v.prefix, v.left, v.right, v.noise), (0, 0, 0, 2));
}
