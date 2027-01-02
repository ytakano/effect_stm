//! Capacity-limited execution of a single prepared submission.

use super::{LogDelegation, LogSide, LogStats, LogUsage, Program};
use crate::{
    ConflictReason, Error, Fault, Policy, SegmentedError,
    containers::{Failure, Report},
    delegation::{AsyncError, AsyncWorker, Role, RuntimeWorker},
    dispatch::{self, AsyncStore, Domain, Prepared, Store},
    retry::{Access, Request},
    spi::{GrowingBackend, WakerPort},
};

type Capacity = (usize, usize);

mod ports;
pub use ports::{run_async, run_sync};

/// Wrap a generated store for a borrowed or owned delegation runtime.
/// Each worker starts with `R` inline reads and `W` inline writes.
pub struct Adapter<D, const R: usize, const W: usize>(pub D);

#[derive(Clone, Copy)]
pub struct Packet<A, I> {
    args: A,
    identity: I,
    cap: Capacity,
}

// Diagnostics for one invocation of the generated retry loop. The dispatcher
// already sums attempt and conflict counts, but only returns the final result.
#[derive(Clone, Copy, Default)]
struct Part {
    attempts: u32,
    reasons: [u32; 5],
    usage: LogUsage,
}

/// Private scratch and diagnostics, accessible while the worker is idle.
pub struct Context<D: Program<R, W>, const R: usize, const W: usize> {
    pub(super) inner: D::Context,
    first: Option<Part>,
    shortage: Option<LogSide>,
}

impl<D: Program<R, W>, const R: usize, const W: usize> Default for Context<D, R, W> {
    fn default() -> Self {
        Self {
            inner: D::Context::default(),
            first: None,
            shortage: None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Reply<T>(T, Part);

// Async dispatch carries dependencies separately. Borrowed dispatch carries
// them here so a condition failure can survive a synchronous handoff as well.
#[derive(Clone, Copy)]
pub struct Failed<H> {
    failure: Failure,
    shortage: Option<SegmentedError>,
    retry: H,
    part: Part,
}

impl<H: Default> From<Error> for Failed<H> {
    fn from(error: Error) -> Self {
        // Only preflight failures take this conversion. Execution always
        // preserves the generated container failure and its diagnostics.
        Self {
            failure: match error {
                Error::WouldBlock => Failure::Stm(Fault::WouldBlock),
                _ => Failure::Invalid,
            },
            shortage: None,
            retry: H::default(),
            part: Part::default(),
        }
    }
}

impl<H: Copy + Default + Send> dispatch::Failure for Failed<H> {
    fn is_retry_limit(&self) -> bool {
        matches!(self.failure, Failure::RetryLimit { .. })
    }

    fn can_route_by_conflict(&self) -> bool {
        // A failed table pin can precede the backend's conflict hint reset.
        !matches!(
            self.failure,
            Failure::RetryLimit {
                last: ConflictReason::Begin
            }
        )
    }
}

fn fits(required: Capacity, available: Capacity) -> bool {
    required.0 <= available.0 && required.1 <= available.1
}

type Dispatched<T, H> = dispatch::Report<Reply<T>, Failed<H>>;

impl<D: Program<R, W>, const R: usize, const W: usize> Adapter<D, R, W> {
    fn execute<I, H>(
        &self,
        cx: &mut Context<D, R, W>,
        packet: Packet<D::Args, I>,
        policy: Policy,
        dependency: impl FnOnce(Option<Access>) -> H,
    ) -> Request<Dispatched<D::Reply, H>>
    where
        H: Copy + Default + Send,
    {
        if self.0.closed() {
            return dispatch::rejected(Error::WouldBlock);
        }
        D::B::start_log_run::<R, W>(D::scratch(&mut cx.inner), packet.cap);
        let Request { report, retry } = self.0.execute(&mut cx.inner, packet.args, policy);
        let part = Part {
            attempts: report.attempts,
            reasons: report.reasons,
            usage: D::B::log_usage::<R, W>(D::scratch(&mut cx.inner)),
        };
        // The issuer runs first. Further retries and any peer executions on
        // this scratch must not replace that initial observation.
        cx.first.get_or_insert(part);
        let result = match report.result {
            Ok(value) => Ok(Reply(value, part)),
            Err(failure) => Err(Failed {
                failure,
                shortage: report.shortage,
                retry: dependency(retry),
                part,
            }),
        };
        Request {
            report: dispatch::Report {
                result,
                attempts: report.attempts,
                conflicts: report.conflicts,
            },
            retry,
        }
    }
}

impl<D: Program<R, W>, const R: usize, const W: usize> AsyncStore for Adapter<D, R, W> {
    type Backend = D::B;
    type Context = Context<D, R, W>;
    type Request = Packet<D::Args, u64>;
    type Reply = Reply<D::Reply>;
    type Failure = Failed<()>;

    fn key_count(&self) -> usize {
        self.0.key_count()
    }
    fn context(&self) -> Self::Context {
        Context::default()
    }
    fn conflict_slot(cx: &Self::Context) -> Option<usize> {
        D::conflict_slot(&cx.inner)
    }
    fn can_execute(cx: &Self::Context, packet: Self::Request) -> bool {
        fits(packet.cap, D::capacity(&cx.inner))
    }
    fn request(
        domain: &Domain<Self>,
        cx: &mut Self::Context,
        packet: Self::Request,
        policy: Policy,
    ) -> Request<Dispatched<D::Reply, ()>> {
        if packet.identity != domain.id() {
            return dispatch::rejected(Error::ForeignStore);
        }
        domain.store().execute(cx, packet, policy, |_| ())
    }
    fn wake_all(&self) {
        self.0.wake_all();
    }
}

impl<D: Program<R, W>, const R: usize, const W: usize> Store for &Adapter<D, R, W> {
    type Backend = D::B;
    type Context = Context<D, R, W>;
    type Request = Packet<D::Args, Self>;
    type Reply = Reply<D::Reply>;
    type Failure = Failed<Option<Access>>;

    fn key_count(&self) -> usize {
        self.0.key_count()
    }
    fn context(&self) -> Self::Context {
        Context::default()
    }
    fn conflict_slot(cx: &Self::Context) -> Option<usize> {
        D::conflict_slot(&cx.inner)
    }
    fn can_execute(cx: &Self::Context, packet: Self::Request) -> bool {
        fits(packet.cap, D::capacity(&cx.inner))
    }
    fn run(
        &self,
        cx: &mut Self::Context,
        packet: Self::Request,
        policy: Policy,
    ) -> Dispatched<D::Reply, Option<Access>> {
        if !core::ptr::eq(*self, packet.identity) {
            return dispatch::rejected(Error::ForeignStore).report;
        }
        self.execute(cx, packet, policy, core::convert::identity)
            .report
    }
}

fn prepare<A, I>(packet: Prepared<A>, identity: I, cap: Capacity) -> Prepared<Packet<A, I>> {
    Prepared {
        request: Packet {
            args: packet.request,
            identity,
            cap,
        },
        write_bound: packet.write_bound,
        keys: packet.keys,
    }
}

fn finish<T, H>(
    report: Dispatched<T, H>,
    role: Role,
    first: Option<Part>,
    not_started: bool,
    eligible: bool,
    stats: &mut LogStats,
) -> Report<T> {
    let (result, mut part, shortage) = match report.result {
        Ok(Reply(value, part)) => (Ok(value), part, None),
        Err(error) => (Err(error.failure), error.part, error.shortage),
    };
    if report.attempts != 0 {
        stats.capacity_skips = stats.capacity_skips.saturating_add(u128::from(!eligible));
        stats.not_started = stats.not_started.saturating_add(u128::from(not_started));
        let delegated = matches!(role, Role::Member(_)) && !not_started && part.attempts != 0;
        stats.delegated = stats.delegated.saturating_add(u128::from(delegated));
    }
    stats.record_usage(part.usage);
    if report.attempts > part.attempts {
        // The dispatcher added exactly one initial conflict. A later
        // admission rejection can leave zero attempts in the final part.
        let initial = first.expect("missing first conflict");
        stats.record_usage(initial.usage);
        for (count, extra) in part.reasons.iter_mut().zip(initial.reasons) {
            *count += extra;
        }
    }
    Report {
        result,
        shortage,
        attempts: report.attempts,
        conflicts: report.conflicts,
        reasons: part.reasons,
    }
}

/// Submit once with the issuer's capacity already limited by verified bounds.
pub(super) async fn issue<
    D: Program<R, W>,
    P: WakerPort<Q>,
    const Q: usize,
    const R: usize,
    const W: usize,
>(
    worker: &mut AsyncWorker<'_, Adapter<D, R, W>, P, Q, impl crate::delegation::Delegation>,
    packet: Prepared<D::Args>,
    cap: Capacity,
    mode: LogDelegation,
    stats: &mut LogStats,
) -> Result<Request<Report<D::Reply>>, AsyncError> {
    let eligible = mode == LogDelegation::ActualCapacity || fits(cap, (R, W));
    let packet = prepare(packet, worker.domain().id(), cap);
    worker.context_mut().first = None;
    let Request {
        report: (report, role),
        retry,
    } = worker.issue_prepared(packet, eligible).await?;
    let report = finish(
        report,
        role,
        worker.context_mut().first.take(),
        worker.last_not_started(),
        eligible,
        stats,
    );
    Ok(Request { report, retry })
}

/// Borrowed counterpart for runtimes with an explicit yield hook.
fn issue_sync<D: Program<R, W>, const R: usize, const W: usize>(
    worker: &mut RuntimeWorker<'_, &Adapter<D, R, W>, impl crate::delegation::Delegation>,
    packet: Prepared<D::Args>,
    cap: Capacity,
    mode: LogDelegation,
    stats: &mut LogStats,
) -> Request<Report<D::Reply>> {
    let eligible = mode == LogDelegation::ActualCapacity || fits(cap, (R, W));
    let packet = prepare(packet, *worker.store(), cap);
    worker.context_mut().first = None;
    let (report, role) = worker.issue_prepared(packet, eligible);
    let retry = report.result.as_ref().err().and_then(|e| e.retry);
    let report = finish(
        report,
        role,
        worker.context_mut().first.take(),
        worker.last_not_started(),
        eligible,
        stats,
    );
    Request { report, retry }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::super::{GrowingGroupedSsStm, GrowingSsStm, LogSide, VerifiedShortage};
    use super::*;
    use crate::{
        Attempt, Backend,
        client::{SetupError, delegate::block_on},
        containers::Retries,
        delegation::{AsyncRuntime, Runtime},
        spi::VersionGroups,
    };
    use core::{
        convert::Infallible,
        pin::pin,
        task::{Context as Task, Waker},
    };
    use std::{
        sync::{
            Mutex,
            mpsc::{Receiver, Sender, channel},
        },
        thread,
        time::Duration,
    };

    const TIMEOUT: Duration = Duration::from_secs(10);
    struct Pair;
    impl VersionGroups for Pair {
        const FIXED: &'static [(usize, usize)] = &[(1, 0)];
    }

    struct Script<B: Backend> {
        cells: B::Store<3>,
        elected: Sender<()>,
        resume: Mutex<Receiver<()>>,
    }

    struct Local<B: Backend>(B::Scratch<1, 1>);
    impl<B: Backend> Default for Local<B> {
        fn default() -> Self {
            Self(B::scratch())
        }
    }

    #[derive(Clone, Copy)]
    enum Call {
        Warm,
        Leader,
        Write(usize),
    }
    impl Call {
        fn packet(self) -> Prepared<Self> {
            Prepared::new(
                self,
                if matches!(self, Self::Write(2)) { 2 } else { 1 },
                &[0],
            )
        }
    }

    impl<B: GrowingBackend> Program<1, 1> for Script<B> {
        type B = B;
        type Args = Call;
        type Reply = u32;
        type Context = Local<B>;
        type Manager = ();
        type GrowthFailure<'a> = Infallible;
        const SEGMENTS: u32 = 0;
        fn manager() -> Result<(), SetupError> {
            Ok(())
        }
        fn grow(
            &self,
            _: &mut (),
            _: VerifiedShortage,
        ) -> crate::segmented::GrowthStep<Infallible> {
            unreachable!()
        }
        fn scratch(cx: &mut Local<B>) -> &mut B::Scratch<1, 1> {
            &mut cx.0
        }
        fn capacity(cx: &Local<B>) -> Capacity {
            B::log_capacity(&cx.0)
        }
        fn conflict_slot(_: &Local<B>) -> Option<usize> {
            None
        }
        fn key_count(&self) -> usize {
            1
        }
        fn wake_all(&self) {}
        fn closed(&self) -> bool {
            false
        }

        fn execute(&self, cx: &mut Local<B>, call: Call, policy: Policy) -> Request<Report<u32>> {
            let first = policy == Policy::max_attempts(1).unwrap();
            // Pause outside the attempt while the leader's lane is open.
            if matches!(call, Call::Leader) && !first {
                self.elected.send(()).unwrap();
                self.resume.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
            }
            let mut retries = Retries::default();
            let mut retry_conflict = policy == Policy::max_attempts(2).unwrap();
            loop {
                let mut tx = B::begin(&self.cells, &mut cx.0).unwrap();
                let result = match call {
                    Call::Warm => {
                        tx.abort();
                        Err(Fault::Conflict(ConflictReason::Begin))
                    }
                    Call::Leader if first => {
                        tx.abort();
                        Err(Fault::Conflict(ConflictReason::Validation))
                    }
                    Call::Leader => {
                        tx.write(2, 73).unwrap();
                        tx.commit().map(|()| 73)
                    }
                    Call::Write(_) if first => {
                        tx.read(0).unwrap();
                        tx.abort();
                        Err(Fault::Conflict(ConflictReason::Read))
                    }
                    Call::Write(_) if retry_conflict => {
                        retry_conflict = false;
                        tx.abort();
                        Err(Fault::Conflict(ConflictReason::WriteLock))
                    }
                    Call::Write(words) => {
                        tx.write(0, 23).unwrap();
                        if words == 2
                            && let Err(fault) = tx.write(1, 42)
                        {
                            tx.abort();
                            Err(fault)
                        } else {
                            tx.commit().map(|()| 23)
                        }
                    }
                };
                if let Some(report) = retries.finish(policy, result.map_err(Failure::Stm), None) {
                    return Request {
                        report,
                        retry: None,
                    };
                }
            }
        }
    }

    fn fixture<B: GrowingBackend>() -> (Adapter<Script<B>, 1, 1>, Receiver<()>, Sender<()>) {
        let (elected, open) = channel();
        let (resume, wait) = channel();
        (
            Adapter(Script {
                cells: B::init([0; 3]),
                elected,
                resume: Mutex::new(wait),
            }),
            open,
            resume,
        )
    }

    fn grow<B: GrowingBackend>(cx: &mut Local<B>) {
        B::grow_log(&mut cx.0, LogSide::Write, 2, 1, usize::MAX).unwrap();
    }

    fn scenarios<B: GrowingBackend>() {
        use LogDelegation::{ActualCapacity, CommonCapacity};
        for (mode, issuer, executor, words) in [
            (CommonCapacity, 2, 1, 1),
            (CommonCapacity, 1, 2, 2),
            (ActualCapacity, 2, 1, 2),
            (ActualCapacity, 2, 2, 2),
        ] {
            let (db, open, resume) = fixture::<B>();
            let runtime = AsyncRuntime::builder(db)
                .max_delegates(2)
                .max_attempts(3)
                .build()
                .unwrap();
            let mut leader = runtime.worker().unwrap();
            let mut member = runtime.worker().unwrap();
            for (worker, capacity) in [(&mut leader, executor), (&mut member, issuer)] {
                if capacity > 1 {
                    grow(&mut worker.context_mut().inner);
                }
                for _ in 0..32 {
                    let request = block_on(issue(
                        worker,
                        Call::Warm.packet(),
                        (1, 1),
                        mode,
                        &mut LogStats::default(),
                    ))
                    .unwrap();
                    assert_eq!(request.report.conflicts, 3);
                }
                assert!(worker.delegation_enabled());
            }
            let bytes = B::log_bytes(&leader.context_mut().inner.0);
            let mut stats = LogStats::default();
            let cap = (1, issuer.min(words));
            let request = thread::scope(|scope| {
                let job = scope.spawn(|| {
                    let mut own = LogStats::default();
                    let request = block_on(issue(
                        &mut leader,
                        Call::Leader.packet(),
                        (1, 1),
                        mode,
                        &mut own,
                    ))
                    .unwrap();
                    assert_eq!(request.report.result, Ok(73));
                    assert_eq!(request.report.reasons, [0, 0, 0, 0, 1]);
                    assert_eq!((own.usage.reads, own.usage.writes), (0, 1));
                    assert_eq!((own.delegated, own.not_started), (0, 0));
                });
                open.recv_timeout(TIMEOUT).unwrap();
                let mut future = pin!(issue(
                    &mut member,
                    Call::Write(words).packet(),
                    cap,
                    mode,
                    &mut stats
                ));
                assert!(
                    future
                        .as_mut()
                        .poll(&mut Task::from_waker(Waker::noop()))
                        .is_pending()
                );
                resume.send(()).unwrap();
                job.join().unwrap();
                block_on(future).unwrap()
            });
            let handback = executor < cap.1;
            let full = issuer < words;
            assert_eq!(member.last_not_started(), handback);
            assert_eq!(
                (stats.delegated, stats.not_started),
                (u128::from(!handback), u128::from(handback))
            );
            assert_eq!((request.report.attempts, request.report.conflicts), (3, 2));
            assert_eq!(request.report.reasons, [0, 1, 1, 0, 0]);
            assert_eq!(
                request.report.result,
                if full {
                    Err(Failure::Stm(Fault::WriteFull))
                } else {
                    Ok(23)
                }
            );
            assert_eq!((stats.usage.reads, stats.usage.writes), cap);
            assert_eq!(B::log_bytes(&leader.context_mut().inner.0), bytes);
            drop((leader, member));
            let values = B::into_values(runtime.into_store().0.cells);
            assert_eq!(
                values,
                if full {
                    [0, 0, 73]
                } else if words == 2 {
                    [23, 42, 73]
                } else {
                    [23, 0, 73]
                }
            );
        }
    }

    #[test]
    fn delegated_execution_obeys_both_capacities_and_preserves_issuer_diagnostics() {
        scenarios::<GrowingSsStm>();
        scenarios::<GrowingGroupedSsStm<Pair>>();
    }

    fn borrowed<B: GrowingBackend>() {
        type Borrowed<'a, B> = &'a Adapter<Script<B>, 1, 1>;
        let (store, _, _) = fixture::<B>();
        let mut cx = Store::context(&&store);
        let short = prepare(Call::Write(1).packet(), &store, (1, 1)).request;
        let long = prepare(Call::Write(2).packet(), &store, (1, 2)).request;
        let narrow = Packet {
            cap: (1, 1),
            ..long
        };
        let policy = Policy::max_attempts(2).unwrap();
        assert!(<Borrowed<B> as Store>::can_execute(&cx, short));
        assert!(!<Borrowed<B> as Store>::can_execute(&cx, long));
        assert!(!<Borrowed<B> as Store>::can_execute(
            &cx,
            Packet {
                cap: (2, 1),
                ..short
            }
        ));
        assert!(Store::run(&&store, &mut cx, short, policy).result.is_ok());
        grow(&mut cx.inner);
        let bytes = B::log_bytes(&cx.inner.0);
        assert!(<Borrowed<B> as Store>::can_execute(&cx, long));
        let reply = Store::run(&&store, &mut cx, narrow, policy);
        assert!(matches!(
            reply.result,
            Err(Failed {
                failure: Failure::Stm(Fault::WriteFull),
                ..
            })
        ));
        assert!(Store::run(&&store, &mut cx, long, policy).result.is_ok());
        assert_eq!(B::log_bytes(&cx.inner.0), bytes);
        assert_eq!(B::into_values(store.0.cells), [23, 42, 0]);
    }

    #[test]
    fn borrowed_leader_checks_both_dimensions_and_reapplies_the_limit() {
        borrowed::<GrowingSsStm>();
        borrowed::<GrowingGroupedSsStm<Pair>>();
    }

    #[test]
    fn foreign_packets_are_rejected_before_any_attempt() {
        let (first, _, _) = fixture::<GrowingSsStm>();
        let (other, _, _) = fixture::<GrowingSsStm>();
        let mut cx = Context::default();
        let packet = Call::Write(1).packet();
        let policy = Policy::max_attempts(3).unwrap();
        let foreign = prepare(packet, &first, (1, 1)).request;
        let reply = Store::run(&&other, &mut cx, foreign, policy);
        assert_eq!(reply.attempts, 0);
        let first = Domain::new(first).unwrap();
        let other = Domain::new(other).unwrap();
        let foreign = prepare(packet, first.id(), (1, 1)).request;
        let reply = AsyncStore::request(&other, &mut cx, foreign, policy);
        assert_eq!(reply.report.attempts, 0);
        assert!(cx.first.is_none());
        assert_eq!(
            GrowingSsStm::into_values(other.into_store().0.cells),
            [0; 3]
        );
    }

    #[test]
    fn common_capacity_bypasses_delegation_on_both_runtimes() {
        let (store, _, _) = fixture::<GrowingSsStm>();
        let mode = LogDelegation::CommonCapacity;
        let packet = Call::Write(2).packet();
        let mut stats = LogStats::default();
        {
            let rt = Runtime::builder(&store)
                .max_delegates(2)
                .max_attempts(3)
                .build()
                .unwrap();
            let mut worker = rt.worker().unwrap();
            grow(&mut worker.context_mut().inner);
            for _ in 0..32 {
                let request =
                    issue_sync(&mut worker, Call::Warm.packet(), (1, 1), mode, &mut stats);
                assert_eq!(request.report.conflicts, 3);
            }
            assert!(worker.delegation_enabled());
            let req = issue_sync(&mut worker, packet, (1, 2), mode, &mut stats);
            assert_eq!((req.report.attempts, req.report.result), (1, Ok(23)));
            assert_eq!(stats.capacity_skips, 1);
        }
        let rt = AsyncRuntime::builder(store)
            .max_delegates(2)
            .max_attempts(3)
            .build()
            .unwrap();
        let mut worker = rt.worker().unwrap();
        grow(&mut worker.context_mut().inner);
        for _ in 0..32 {
            let req = block_on(issue(
                &mut worker,
                Call::Warm.packet(),
                (1, 1),
                mode,
                &mut stats,
            ))
            .unwrap();
            assert_eq!(req.report.conflicts, 3);
        }
        assert!(worker.delegation_enabled());
        let req = block_on(issue(&mut worker, packet, (1, 2), mode, &mut stats)).unwrap();
        assert_eq!((req.report.attempts, req.report.result), (1, Ok(23)));
        assert_eq!(stats.capacity_skips, 2);
        assert_eq!((stats.delegated, stats.not_started), (0, 0));
    }
}
