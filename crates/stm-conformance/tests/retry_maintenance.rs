//! Maintenance through generated stores, including rights held across close.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;

use std::{
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    task::{Context as TaskContext, Poll, Wake, Waker},
    thread,
    time::Duration,
};
use stm::{
    AttemptLog, Backend, Error, Fault, Policy, RebaseError, SegmentedError, WaitError, WaitPolicy,
    WaitPoll,
    containers::Failure,
    spi::{ParkPort, WaitInterrupt, WaitPort},
};
use stm_backends::Tl2;
use stm_host::{
    GrowthError, GrowthPolicy, GrowthStatus, Host, HostWaitPort, Manager, Resumed, Spare,
    TrimOutcome, run_with_growth, segmented,
};

fn policy() -> Policy {
    Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}
const WAIT: WaitPolicy = WaitPolicy::max_resubmissions(16);
const GROW: GrowthPolicy = GrowthPolicy {
    max_additions: 1,
    max_resubmissions: 1,
};

macro_rules! pending {
    ($poll:expr) => {
        match $poll {
            WaitPoll::Pending(handle) => handle,
            WaitPoll::Ready(report) => panic!("expected suspension: {report:?}"),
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

stm::stm_module! {
    pub mod fixed {
        pub shared { n: u32 = 0 }
        pub transaction watch() -> u32 { check(read(n) != 0); read(n) }
        pub transaction put() -> u32 { write(n, 9); read(n) }
    }
}

fn close<B: Backend>()
where
    for<'t> B::Tx<'t, { fixed::CELLS }, { fixed::READ_BOUND }, { fixed::WRITE_BOUND }>: AttemptLog,
{
    use fixed::*;
    let port = HostWaitPort::new();
    let db = Stm::<B>::new().unwrap().with_waiters::<1, _>(&port);
    let mut cx = Context::<B>::new();
    let write = put::bind(&db).unwrap();
    let task = pending!(watch::bind(&db).unwrap().poll(&mut cx, policy(), WAIT));
    db.close_waiters();
    db.close_waiters();
    assert!(db.waiters_closed());
    let result = ready!(task.resume());
    assert_eq!(result.error, Some(WaitError::Maintenance));
    assert_eq!((result.stats.attempts, result.stats.wakes), (2, 1));
    assert!(port.ticket(0).is_none());
    for r in [
        write.run(&mut cx, policy()),
        write.run_metered(&mut cx, policy()),
    ] {
        assert_eq!(r.result, Err(Failure::Stm(Fault::WouldBlock)));
        assert_eq!(r.attempts, 0);
    }
    let stopped = write.run_wait(&mut cx, policy(), WAIT);
    assert_eq!(stopped.error, Some(WaitError::Maintenance));
    assert_eq!(stopped.last, None);
    assert_eq!(db.into_values().n, 0);
}

#[test]
fn close_wakes_pending_and_blocks_existing_bindings() {
    backends::for_backends!(B => close::<B>());
}

#[derive(Default)]
struct Count(AtomicUsize);
impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, SeqCst);
    }
}

#[test]
fn async_maintenance_retires_the_waker_before_ready() {
    use fixed::*;
    let port = HostWaitPort::new();
    let mut db = Stm::<Tl2>::new().unwrap().with_waiters::<1, _>(&port);
    let mut cx = Context::<Tl2>::new();
    let count = Arc::new(Count::default());
    let waker = Waker::from(count.clone());
    let mut task = TaskContext::from_waker(&waker);
    {
        let mut f = pin!(watch::bind(&db).unwrap().run_async(&mut cx, policy(), WAIT));
        assert!(f.as_mut().poll(&mut task).is_pending());
        db.close_waiters();
        assert_eq!(count.0.load(SeqCst), 1);
        let Poll::Ready(report) = f.as_mut().poll(&mut task) else {
            panic!()
        };
        assert_eq!(report.error, Some(WaitError::Maintenance));
        assert!(port.ticket(0).is_none());
        assert_eq!(Arc::strong_count(&count), 2);
    }
    db.rebase().unwrap();
    assert!(!db.waiters_closed());
    assert_eq!(put::bind(&db).unwrap().run(&mut cx, policy()).result, Ok(9));
}

struct Gate {
    host: HostWaitPort<1>,
    before_arm: bool,
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}
impl Gate {
    fn pause(&self) {
        self.entered.send(()).unwrap();
        self.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
    }
}
impl WaitPort<1> for Gate {
    fn storage(&self) -> stm::spi::WaitStorageRef<'_> {
        self.host.storage()
    }
    fn register(&self, slot: usize) {
        self.host.register(slot);
        if self.before_arm {
            self.pause();
        }
    }
    fn unregister(&self, slot: usize) {
        self.host.unregister(slot);
    }
    fn wake(&self, slot: usize) {
        self.host.wake(slot);
    }
}
impl ParkPort<1> for Gate {
    fn park_if_armed(&self, slot: usize, armed: impl Fn() -> bool) -> Result<(), WaitInterrupt> {
        assert!(!self.before_arm);
        self.pause();
        self.host.park_if_armed(slot, armed)
    }
}

#[test]
fn close_during_registration_or_immediately_before_park_ends_the_sync_call() {
    use fixed::*;
    for before_arm in [true, false] {
        let (entered, ready) = mpsc::channel();
        let (go, release) = mpsc::channel();
        let port = Gate {
            host: HostWaitPort::with_timeout(Duration::from_secs(10)),
            before_arm,
            entered,
            release: Mutex::new(release),
        };
        let db = Stm::<Tl2>::new().unwrap().with_waiters::<1, _>(&port);
        let mut cx = Context::<Tl2>::new();
        thread::scope(|scope| {
            let task = scope.spawn(|| watch::bind(&db).unwrap().run_wait(&mut cx, policy(), WAIT));
            ready.recv_timeout(Duration::from_secs(10)).unwrap();
            db.close_waiters();
            go.send(()).unwrap();
            let report = task.join().unwrap();
            assert_eq!(report.error, Some(WaitError::Maintenance));
            assert_eq!(report.stats.attempts, if before_arm { 1 } else { 2 });
        });
        assert!(port.host.ticket(0).is_none());
    }
}

#[test]
fn a_forgotten_waiter_prevents_reopening() {
    use fixed::*;
    let mut db = Stm::<Tl2>::new()
        .unwrap()
        .with_waiters::<1, _>(HostWaitPort::new());
    let mut cx = Context::<Tl2>::new();
    std::mem::forget(pending!(watch::bind(&db).unwrap().poll(
        &mut cx,
        policy(),
        WAIT
    )));
    for _ in 0..2 {
        assert_eq!(db.rebase(), Err(RebaseError::Registered));
        assert!(db.waiters_closed());
        assert_eq!(put::bind(&db).unwrap().run(&mut cx, policy()).attempts, 0);
    }
}

stm::stm_module! {
    pub mod jobs {
        pub shared { #[growable] list: List<u32, 1> }
        pub transaction watch() -> u32 {
            check(list.len() != 0);
            let x = list.peek_front();
            check(x == 42);
            x
        }
        pub transaction put(x: u32, fail: bool) -> u32 {
            list.push_back(x);
            if fail { abort(7); }
            x
        }
        pub transaction remove() -> u32 { list.pop_front() }
    }
}

stm::stm_module! {
    pub mod linked {
        pub struct Node { item: u32, next: Ref<Node> }
        pub layout Pair { nodes: SegmentedPool<2, 1, Node, FreeList> }
        pub transaction init(p: SegmentedPool<2, 1, Node>) -> u32 {
            let anchor = alloc(p);
            write(p.root, anchor);
            1
        }
        pub transaction put(p: SegmentedPool<2, 1, Node>, x: u32, fail: bool) -> u32 {
            let a = alloc(p);
            write(p[a].item, x);
            write(p.tail, a);
            if fail { abort(7); }
            x
        }
        pub transaction watch(p: SegmentedPool<2, 1, Node>) -> u32 {
            let a = read(p.tail);
            check(!is_null(a));
            let x = read(p[a].item);
            check(x == 42);
            x
        }
        pub transaction remove(p: SegmentedPool<2, 1, Node>) -> u32 {
            let a = read(p.tail);
            let anchor = read(p.root);
            write(p[anchor].next, a);
            let x = read(p[a].item);
            write(p.tail, null(p));
            free(p, a);
            x
        }
        pub transaction stale(p: SegmentedPool<2, 1, Node>) -> u32 {
            let anchor = read(p.root);
            let old = read(p[anchor].next);
            read(p[old].item)
        }
    }
}

#[derive(Default)]
struct Events(AtomicUsize, AtomicUsize, stm::spi::WaitStorage<1, 64>);
impl WaitPort<2> for Events {
    fn storage(&self) -> stm::spi::WaitStorageRef<'_> {
        self.2.as_ref()
    }
    fn register(&self, _: usize) {}
    fn unregister(&self, _: usize) {}
    fn wake(&self, slot: usize) {
        let count = if slot == 0 { &self.0 } else { &self.1 };
        count.fetch_add(1, SeqCst);
    }
}

// One parked observer per commit boundary. Pausing after the failed
// condition must leave no table guard or STM resource pinned.
macro_rules! management {
    ($db:ident, $port:ident, $cx:ident, $delayed:ident, $other:ident, $watch:expr, $put:ident, $remove:expr,
     $shortage:expr, $aborted:expr, $max:expr, $extra:block) => {{
        assert_eq!($db.wait_buckets(), 0);
        let management = $db.management();
        let mut manager = Manager::new(policy()).unwrap();
        let mut trim = management.trim_manager::<270, 72>(policy(), $max).unwrap();
        let mut observer = pending!($watch.poll(&mut $cx, policy(), WAIT));
        let shortage = $shortage;
        assert_eq!($port.0.load(SeqCst), 0);
        let right = management.reserve(shortage, &mut manager).result.unwrap().unwrap();
        assert_eq!($port.0.load(SeqCst), 1);
        observer = pending!(observer.resume());
        assert_eq!(management.reserve(shortage, &mut manager).result.unwrap_err(), GrowthError::InProgress);
        assert!(observer.registration().is_armed().unwrap());
        right.cancel(&mut manager).result.unwrap();
        assert_eq!($port.0.load(SeqCst), 2);
        observer = pending!(observer.resume());
        let right = management.reserve(shortage, &mut manager).result.unwrap().unwrap();
        assert_eq!($port.0.load(SeqCst), 3);
        observer = pending!(observer.resume());
        let prepared = right.prepare(&mut manager).unwrap();
        assert!(observer.registration().is_armed().unwrap());
        prepared.publish(&mut manager).result.unwrap();
        assert_eq!($port.0.load(SeqCst), 4);
        observer = pending!(observer.resume());
        assert!(management.reserve(shortage, &mut manager).result.unwrap().is_none());
        assert!(observer.registration().is_armed().unwrap());
        assert_eq!($put(17, false).run(&mut $other, policy()).result, Ok(17));
        assert_eq!($port.0.load(SeqCst), 5);
        observer = pending!(observer.resume());
        assert_eq!(management.try_trim(&mut trim, Spare::None).result, Ok(TrimOutcome::InUse));
        assert!(observer.registration().is_armed().unwrap());
        // This second observer has read the live node. Keep it suspended
        // through removal, physical reclamation and reuse of the same slot.
        let delayed = pending!($watch.poll(&mut $delayed, policy(), WAIT));
        assert_eq!($remove.run(&mut $other, policy()).result, Ok(17));
        assert_eq!($port.0.load(SeqCst), 6);
        observer = pending!(observer.resume());
        assert!(matches!(management.try_trim(&mut trim, Spare::None).result, Ok(TrimOutcome::Removed { .. })));
        assert_eq!($port.0.load(SeqCst), 7);
        observer = pending!(observer.resume());
        assert_eq!(management.try_reclaim(), Ok(None));
        assert!(observer.registration().is_armed().unwrap());
        // The failing user transaction cannot generate a notification.
        // Its automatic management updates must wake the observer.
        let failed = run_with_growth($put(99, true), &mut $other, policy(), &mut manager, GROW);
        assert!(matches!(failed.status, GrowthStatus::Complete));
        assert_eq!((failed.additions, failed.resubmissions), (1, 1));
        assert_eq!(failed.user.result, Err($aborted));
        assert_eq!($port.0.load(SeqCst), 8);
        observer = pending!(observer.resume());
        assert_eq!($put(42, false).run(&mut $other, policy()).result, Ok(42));
        assert_eq!($port.0.load(SeqCst), 9);
        let done = ready!(observer.resume());
        assert_eq!(done.error, None);
        assert_eq!(done.last.unwrap().result, Ok(42));
        assert_eq!($port.1.load(SeqCst), 1);
        let fresh = ready!(delayed.resume());
        assert_eq!(fresh.error, None);
        assert_eq!(fresh.last.unwrap().result, Ok(42));
        $extra
        $db.close_waiters();
        assert_eq!(management.reserve(shortage, &mut manager).result.unwrap_err(), GrowthError::InProgress);
        assert_eq!(management.try_reclaim(), Err(GrowthError::InProgress));
        assert_eq!(management.try_trim(&mut trim, Spare::None).result, Err(GrowthError::InProgress));
        let closed = run_with_growth($put(10, false), &mut $other, policy(), &mut manager, GROW);
        assert_eq!(closed.user.attempts, 0);
        assert_eq!(closed.management_counts.attempts, 0);
    }};
}

#[test]
fn shared_management_only_wakes_on_observable_changes() {
    use jobs::*;
    backends::for_backends!(B => {
        let port = Events::default();
        let builder = Stm::<B>::hosted(Host);
        let budget = builder.maximum_bytes().unwrap();
        let db = builder.budget(budget).new().unwrap().with_waiters::<2,_>(&port);
        let mut cx = Context::<B>::new();
        let mut delayed = Context::<B>::new();
        let mut other = Context::<B>::new();
        let put = |x, fail| put::bind(&db, x, fail).unwrap();
        management!(db, port, cx, delayed, other, watch::bind(&db).unwrap(), put,
            remove::bind(&db).unwrap(), put(17, false).run(&mut other, policy()).shortage.unwrap(),
            Failure::Stm(Fault::Aborted(7)), 1, {});
        assert!(db.into_values().unwrap().list().eq([42]));
    });
}

#[test]
fn segmented_management_rejects_the_stale_link_after_republishing() {
    use linked::*;
    backends::for_backends!(B => {
        let port = Events::default();
        let db = Stm::<B>::with_layout(segmented(Pair::new().initial_segments(1)))
            .unwrap().with_waiters::<2,_>(&port);
        let mut cx = Context::<B, 48, 48>::new();
        let mut delayed = Context::<B, 48, 48>::new();
        let mut other = Context::<B, 48, 48>::new();
        assert_eq!(init::bind_wait(&db, db.nodes()).unwrap().run(&mut cx, policy()).result, Ok(1));
        let put = |x, fail| put::bind_wait(&db, db.nodes(), x, fail).unwrap();
        management!(db, port, cx, delayed, other, watch::bind_wait(&db, db.nodes()).unwrap(), put,
            remove::bind_wait(&db, db.nodes()).unwrap(), put(17, false).run(&mut other, policy()).result.unwrap_err(),
            SegmentedError::Stm(Error::Aborted(7)), 2, {
                assert_eq!(stale::bind_wait(&db, db.nodes()).unwrap().run(&mut cx, policy()).result,
                    Err(SegmentedError::Stm(Error::InvalidRef)));
            });
    });
}

#[test]
fn rebase_reopens_fixed_and_segmented_stores_after_draining() {
    macro_rules! backend {
        ($ty:ty) => {{
            type B = $ty;
            {
                use fixed::*;
                let mut db = Stm::<B>::new()
                    .unwrap()
                    .with_waiters::<1, _>(HostWaitPort::new());
                let mut cx = Context::<B>::new();
                let pending = pending!(watch::bind(&db).unwrap().poll(&mut cx, policy(), WAIT));
                db.close_waiters();
                assert_eq!(ready!(pending.resume()).error, Some(WaitError::Maintenance));
                db.rebase().unwrap();
                assert!(!db.waiters_closed());
                assert_eq!(put::bind(&db).unwrap().run(&mut cx, policy()).result, Ok(9));
            }
            {
                use linked::*;
                let mut db = Stm::<B>::with_layout(segmented(Pair::new().initial_segments(1)))
                    .unwrap()
                    .with_waiters::<1, _>(HostWaitPort::new());
                let mut cx = Context::<B, 48, 48>::new();
                let pending = pending!(watch::bind_wait(&db, db.nodes()).unwrap().poll(
                    &mut cx,
                    policy(),
                    WAIT
                ));
                db.close_waiters();
                assert_eq!(ready!(pending.resume()).error, Some(WaitError::Maintenance));
                db.rebase().unwrap();
                assert!(!db.waiters_closed());
                assert_eq!(
                    init::bind_wait(&db, db.nodes())
                        .unwrap()
                        .run(&mut cx, policy())
                        .result,
                    Ok(1)
                );
            }
            {
                use jobs::*;
                let mut db = Stm::<B>::hosted(Host)
                    .budget(1 << 22)
                    .new()
                    .unwrap()
                    .with_waiters::<1, _>(HostWaitPort::new());
                let mut cx = Context::<B>::new();
                let mut manager = Manager::new(policy()).unwrap();
                let stop = put::bind(&db, 3, false).unwrap().run(&mut cx, policy());
                let r = db
                    .management()
                    .reserve(stop.shortage.unwrap(), &mut manager)
                    .result
                    .unwrap()
                    .unwrap();
                let prepared = r.prepare(&mut manager).unwrap();
                db.close_waiters();
                let failure = prepared.publish(&mut manager).result.unwrap_err();
                assert_eq!(failure.error, GrowthError::InProgress);
                failure.prepared.park().unwrap();
                assert!(matches!(db.resume_growth(), Err(RebaseError::NotRebased)));
                db.rebase().unwrap();
                assert!(!db.waiters_closed());
                let Some(Resumed::Prepared(right)) = db.resume_growth().unwrap() else {
                    panic!()
                };
                right.publish(&mut manager).result.unwrap();
                assert!(db.resume_growth().unwrap().is_none());
                assert_eq!(
                    put::bind(&db, 3, false)
                        .unwrap()
                        .run(&mut cx, policy())
                        .result,
                    Ok(3)
                );
                assert!(db.into_values().unwrap().list().eq([3]));
            }
        }};
    }
    backend!(stm_backends::Tl2);
    backend!(stm_backends::Dctl);
    backend!(stm_backends::Dcotl);
    backend!(stm_backends::TwoPlsf);
    backend!(stm_backends::Multiverse);
    backend!(stm_backends::Norec);
    #[cfg(feature = "version32")]
    {
        backend!(stm_backends::v32::Tl2);
        backend!(stm_backends::v32::Dctl);
        backend!(stm_backends::v32::Dcotl);
        backend!(stm_backends::v32::TwoPlsf);
        backend!(stm_backends::v32::Multiverse);
        backend!(stm_backends::v32::Norec);
    }
}

#[test]
fn a_lost_growth_right_leaves_admission_closed_on_maintenance_failure() {
    use jobs::*;
    let mut db = Stm::<Tl2>::hosted(Host)
        .budget(1 << 22)
        .new()
        .unwrap()
        .with_waiters::<1, _>(HostWaitPort::new());
    let mut cx = Context::<Tl2>::new();
    let mut manager = Manager::new(policy()).unwrap();
    let shortage = put::bind(&db, 3, false)
        .unwrap()
        .run(&mut cx, policy())
        .shortage
        .unwrap();
    // Intentionally abandon the right without parking or cancelling it.
    let _lost = db
        .management()
        .reserve(shortage, &mut manager)
        .result
        .unwrap()
        .unwrap();
    assert_eq!(db.rebase(), Err(RebaseError::Mismatch));
    assert!(db.waiters_closed());
    assert!(matches!(db.resume_growth(), Err(RebaseError::NotRebased)));
    assert_eq!(
        ready!(watch::bind(&db).unwrap().poll(&mut cx, policy(), WAIT)).error,
        Some(WaitError::Maintenance)
    );
}

stm::stm_module! {
    pub mod direct {
        pub transaction watch(n: Var<u32>) -> u32 { check(read(n) != 0); read(n) }
        pub transaction put(n: Var<u32>) -> u32 { write(n, 9); read(n) }
    }
}
stm::stm_module! {
    pub mod legacy {
        pub store { q: RingQueue<u32, 1> }
        pub transaction watch() -> u32 { check(q.len() != 0); q.pop_front() }
        pub transaction put() -> u32 { q.push_back(9); q.len() }
    }
}

#[test]
fn explicit_fixed_and_legacy_stores_resume_with_fresh_bindings() {
    macro_rules! restart {
        ($db:ident, $cx:ident, $other:ident, $watch:expr, $put:expr) => {{
            let pending = pending!($watch.poll(&mut $cx, policy(), WAIT));
            let retained = $put;
            $db.close_waiters();
            assert_eq!(retained.run(&mut $other, policy()).attempts, 0);
            assert_eq!(ready!(pending.resume()).error, Some(WaitError::Maintenance));
            $db.rebase().unwrap();
            assert!(!$db.waiters_closed());
            let next = pending!($watch.poll(&mut $cx, policy(), WAIT));
            $put.run(&mut $other, policy()).result.unwrap();
            assert_eq!(ready!(next.resume()).last.unwrap().result, Ok(9));
        }};
    }
    {
        use direct::*;
        let mut db = Stm::<Tl2>::with_layout(Layout::fixed([0u32]))
            .unwrap()
            .with_waiters::<1, _>(HostWaitPort::new());
        let mut cx = Context::<Tl2, 1, 1>::new();
        let mut other = Context::<Tl2, 1, 1>::new();
        restart!(
            db,
            cx,
            other,
            watch::bind_wait(&db, db.values().at(0).unwrap()).unwrap(),
            put::bind_wait(&db, db.values().at(0).unwrap()).unwrap()
        );
    }
    {
        use legacy::*;
        let mut db = Stm::<Tl2>::new().with_waiters::<1, _>(HostWaitPort::new());
        let mut cx = Context::<Tl2, 8, 8>::new();
        let mut other = Context::<Tl2, 8, 8>::new();
        restart!(
            db,
            cx,
            other,
            watch::bind(&db).unwrap(),
            put::bind(&db).unwrap()
        );
    }
}

// Assign the method items before the compiler knows the concrete owner.
// The return type must still use the ordinary owner's own GAT at each loan.
#[test]
fn maintenance_methods_coerce_to_the_original_function_pointers() {
    type Resumption<R> = Result<Option<R>, RebaseError>;
    type Reset<S> = fn(&mut S) -> Result<(), RebaseError>;
    type Explicit<O> = linked::Segmented<O, linked::Pair>;
    type Container<O> = jobs::__Db<O>;

    fn explicit<O: stm::segmented::Managed + stm::segmented::Maintain>(db: &mut Explicit<O>) {
        let view: fn(&Explicit<O>) -> O::Management<'_> = linked::Segmented::management;
        let reset: Reset<Explicit<O>> = linked::Segmented::rebase;
        let resume: fn(&mut Explicit<O>) -> Resumption<O::Right<'_>> =
            linked::Segmented::resume_growth;
        let _ = view(db);
        reset(db).unwrap();
        assert!(resume(db).unwrap().is_none());
    }

    fn container<O: stm::containers::Shared<{ jobs::FIXED_CELLS }> + stm::containers::Resume>(
        db: &mut Container<O>,
    ) {
        let view: fn(&Container<O>) -> O::Management<'_> = jobs::__Db::management;
        let reset: Reset<Container<O>> = jobs::__Db::rebase;
        let resume: fn(&mut Container<O>) -> Resumption<O::Right<'_>> = jobs::__Db::resume_growth;
        let _ = view(db);
        reset(db).unwrap();
        assert!(resume(db).unwrap().is_none());
    }

    fn reset<S>(db: &mut S, reset: Reset<S>) {
        reset(db).unwrap();
    }
    reset(
        &mut direct::Stm::<Tl2>::with_layout(direct::Layout::fixed([0u32])).unwrap(),
        direct::Stm::rebase,
    );
    reset(&mut fixed::Stm::<Tl2>::new().unwrap(), fixed::Stm::rebase);
    reset(&mut legacy::Stm::<Tl2>::new(), legacy::Stm::rebase);
    explicit(
        &mut linked::Stm::<Tl2>::with_layout(segmented(linked::Pair::new().initial_segments(1)))
            .unwrap(),
    );
    container(
        &mut jobs::Stm::<Tl2>::hosted(Host)
            .budget(1 << 22)
            .new()
            .unwrap(),
    );
}

#[test]
fn generated_wait_constructors_accept_runtime_and_static_ports_and_reject_double_attachment() {
    use stm::WaitInitError;
    use stm_host::HostWait;

    let base = || fixed::Stm::<Tl2>::new().unwrap();
    assert_eq!(base().with_waiters(HostWait::new()).wait_capacity(), 256);
    let explicit = HostWait::with_capacity(1024).unwrap();
    let db = base().try_with_waiters(&explicit).unwrap();
    assert_eq!(db.wait_capacity(), 1024);
    assert!(matches!(
        base().try_with_waiters(&explicit),
        Err(WaitInitError::AlreadyAttached)
    ));
    drop(db);
    let db = direct::Stm::<Tl2>::with_layout(direct::Layout::fixed([0_u32]))
        .unwrap()
        .try_with_waiters(&explicit)
        .unwrap();
    assert_eq!(db.wait_capacity(), 1024);
    drop(db);
    let db = linked::Stm::<Tl2>::with_layout(segmented(linked::Pair::new().initial_segments(1)))
        .unwrap()
        .try_with_waiters(explicit)
        .unwrap();
    assert_eq!(db.wait_capacity(), 1024);
    let legacy = base().with_waiters::<8, _>(HostWaitPort::new());
    assert_eq!(legacy.wait_capacity(), 8);
    assert_eq!(
        base()
            .with_waiters(HostWaitPort::<8>::new())
            .wait_capacity(),
        8
    );
}

#[test]
fn rebase_checks_the_last_block_and_only_reopens_after_draining() {
    use fixed::*;
    use stm::WaitInitError;
    use stm_host::HostWait;

    for forget in [false, true] {
        let port = HostWait::with_capacity(33).unwrap();
        let mut db = Stm::<Tl2>::new().unwrap().with_waiters(&port);
        let mut contexts: Vec<_> = (0..33).map(|_| Context::<Tl2>::new()).collect();
        let mut pending: Vec<_> = contexts
            .iter_mut()
            .map(|cx| pending!(watch::bind(&db).unwrap().poll(cx, policy(), WAIT)))
            .collect();
        let last = pending.pop().unwrap();
        assert_eq!(last.registration().slot(), 32);
        db.close_waiters();
        for task in pending {
            assert_eq!(ready!(task.resume()).error, Some(WaitError::Maintenance));
        }
        if forget {
            std::mem::forget(last);
            assert_eq!(db.rebase(), Err(RebaseError::Registered));
            assert!(db.waiters_closed());
            drop(db);
            assert!(matches!(
                Stm::<Tl2>::new().unwrap().try_with_waiters(&port),
                Err(WaitInitError::AlreadyAttached)
            ));
        } else {
            assert_eq!(ready!(last.resume()).error, Some(WaitError::Maintenance));
            db.rebase().unwrap();
            assert!(!db.waiters_closed());
            assert_eq!(
                put::bind(&db)
                    .unwrap()
                    .run(&mut contexts[32], policy())
                    .result,
                Ok(9)
            );
            assert_eq!(db.into_values().n, 9);
        }
    }
}
