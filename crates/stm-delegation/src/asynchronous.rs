//! Owned scheduling for executors. A worker borrows the runtime inside a task,
//! so moving an Arc into the task requires no self-referential data.
use crate::{
    AdaptiveParticipation, BatchLayout, ConfigError, Delegation, MultiKeyDelegation, RunReport,
    Selector, WorkerError, handoff::Engine,
};
use core::{fmt, future::poll_fn, task::Poll};
use stm::{
    Notify, Policy, WaitError, WaitInitError, WaitPolicy, WaitReport, WaitStats,
    dispatch::{AsyncCall, AsyncStore, AsyncWaitStore, Domain, GrowableError, Prepared},
    retry::{Access, Request, RetryWait},
    segmented::{AsyncGrowthStore, GrowthPolicy},
    spi::WakerPort,
};

/// Construction failed before any worker could issue a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AsyncConfigError {
    Config(ConfigError),
    Port(WaitInitError),
    IdentityExhausted,
}

impl From<ConfigError> for AsyncConfigError {
    fn from(value: ConfigError) -> Self {
        Self::Config(value)
    }
}

impl From<WaitInitError> for AsyncConfigError {
    fn from(value: WaitInitError) -> Self {
        Self::Port(value)
    }
}

impl fmt::Display for AsyncConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(e) => e.fmt(f),
            Self::Port(e) => write!(f, "could not attach reply port: {e:?}"),
            Self::IdentityExhausted => f.write_str("store identity exhausted"),
        }
    }
}
impl core::error::Error for AsyncConfigError {}

/// A rejected binding or an uncertain outcome after a peer unwound.
/// Never automatically replay a request from a poisoned runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AsyncError {
    ForeignStore,
    Poisoned,
}

impl fmt::Display for AsyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ForeignStore => "call bound to a different store",
            Self::Poisoned => "asynchronous delegation group poisoned",
        })
    }
}
impl core::error::Error for AsyncError {}

/// Owns the store, bounded recruitment lanes, and preallocated mailboxes.
/// The reply port must be distinct from the store's condition port.
pub struct AsyncRuntime<
    S: AsyncStore,
    P: WakerPort<Q>,
    const Q: usize,
    D: Delegation = MultiKeyDelegation,
> {
    engine: Engine<S, D, P, Q>,
}

/// Choose the attempt budget, admission strategy and independent reply port.
#[must_use]
pub struct AsyncRuntimeBuilder<S, D = MultiKeyDelegation, P = (), const Q: usize = 0> {
    store: S,
    delegation: D,
    port: P,
    max_delegates: usize,
    max_attempts: u32,
    budget: u32,
}

// The builder does not yet know the reply port type. This specialization is
// only a namespace, never a runtime value or a dynamically dispatched port.
impl<S: AsyncStore> AsyncRuntime<S, &'static dyn WakerPort<0>, 0> {
    pub fn builder(store: S) -> AsyncRuntimeBuilder<S> {
        AsyncRuntimeBuilder {
            store,
            delegation: MultiKeyDelegation,
            port: (),
            max_delegates: 255,
            max_attempts: 0,
            budget: Policy::max_attempts(1).unwrap().instruction_budget(),
        }
    }
}

impl<S: AsyncStore, D: Delegation, P, const Q: usize> AsyncRuntimeBuilder<S, D, P, Q> {
    pub fn max_attempts(mut self, limit: u32) -> Self {
        self.max_attempts = limit;
        self
    }

    pub fn max_delegates(mut self, capacity: usize) -> Self {
        self.max_delegates = capacity;
        self
    }

    pub fn instruction_budget(mut self, budget: u32) -> Self {
        self.budget = budget;
        self
    }

    pub fn delegation<T: Delegation>(self, delegation: T) -> AsyncRuntimeBuilder<S, T, P, Q> {
        AsyncRuntimeBuilder {
            store: self.store,
            delegation,
            port: self.port,
            max_delegates: self.max_delegates,
            max_attempts: self.max_attempts,
            budget: self.budget,
        }
    }

    /// Provide dedicated wake destinations for at least max_delegates workers.
    pub fn reply_port<T: WakerPort<N>, const N: usize>(
        self,
        port: T,
    ) -> AsyncRuntimeBuilder<S, D, ReplyPort<T>, N> {
        AsyncRuntimeBuilder {
            store: self.store,
            delegation: self.delegation,
            port: ReplyPort(port),
            max_delegates: self.max_delegates,
            max_attempts: self.max_attempts,
            budget: self.budget,
        }
    }
}

#[doc(hidden)]
pub struct ReplyPort<P>(P);

impl<S: AsyncStore, D: Delegation, P: WakerPort<Q>, const Q: usize>
    AsyncRuntimeBuilder<S, D, ReplyPort<P>, Q>
{
    pub fn build(self) -> Result<AsyncRuntime<S, P, Q, D>, AsyncConfigError> {
        let engine = Engine::new(
            self.store,
            self.delegation,
            self.port.0,
            self.max_delegates,
            self.max_attempts,
            self.budget,
        )?;
        Ok(AsyncRuntime { engine })
    }
}

#[cfg(feature = "std")]
impl<S: AsyncStore, D: Delegation> AsyncRuntimeBuilder<S, D> {
    /// Allocate a dedicated host reply port without reader buckets.
    pub fn build(self) -> Result<AsyncRuntime<S, stm_host::HostWait, 0, D>, AsyncConfigError> {
        BatchLayout::new(self.max_delegates)?;
        let port = stm_host::HostWait::with_reader_budget(self.max_delegates, 0)?;
        self.reply_port(port).build()
    }
}

impl<S: AsyncStore, P: WakerPort<Q>, const Q: usize, D: Delegation> AsyncRuntime<S, P, Q, D> {
    pub fn store(&self) -> &S {
        self.engine.store()
    }
    pub fn into_store(self) -> S {
        self.engine.into_store()
    }
    pub fn batch_layout(&self) -> BatchLayout {
        self.engine.batch_layout()
    }
    /// Coordination buffers, excluding the store and port-owned buffers.
    pub fn allocated_bytes(&self) -> usize {
        self.engine.allocated_bytes()
    }
    pub fn worker_bytes(&self) -> usize {
        size_of::<AsyncWorker<'_, S, P, Q, D>>()
    }

    /// Register once per task. Overflow workers execute directly.
    pub fn worker(&self) -> Result<AsyncWorker<'_, S, P, Q, D>, WorkerError> {
        let context = self.store().context();
        let id = self.engine.register()?;
        Ok(AsyncWorker {
            engine: &self.engine,
            id,
            registered: id.is_some(),
            last_not_started: false,
            context,
            selector: AdaptiveParticipation.selector(),
        })
    }
}

/// One issuing task's private context and adaptive participation history.
/// Dropping a pending call after a handoff abandons the reply only. The
/// elected worker still executes the request and may commit its writes.
pub struct AsyncWorker<
    'a,
    S: AsyncStore,
    P: WakerPort<Q>,
    const Q: usize,
    D: Delegation = MultiKeyDelegation,
> {
    engine: &'a Engine<S, D, P, Q>,
    id: Option<usize>,
    registered: bool,
    last_not_started: bool,
    context: S::Context,
    selector: Selector,
}

impl<S: AsyncStore, P: WakerPort<Q>, const Q: usize, D: Delegation> Drop
    for AsyncWorker<'_, S, P, Q, D>
{
    fn drop(&mut self) {
        if let Some(id) = self.id {
            self.engine.release(id);
        }
    }
}

/// Exact totals including both independent sources of resubmission.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AsyncCounts {
    pub attempts: u128,
    pub conflicts: u128,
}

/// A management failure carries the original recovery rights, if any.
#[derive(Debug)]
pub enum AsyncGrowthStatus<F> {
    Complete,
    ResubmissionLimit,
    Failure(F),
}

/// Condition and management outcomes remain independently observable.
#[must_use]
pub struct AsyncGrowthRun<T, E, F> {
    pub user: WaitReport<RunReport<T, E>>,
    pub status: AsyncGrowthStatus<F>,
    pub additions: u32,
    pub resubmissions: u32,
    pub user_counts: AsyncCounts,
    pub management_counts: AsyncCounts,
}

enum Action<F> {
    Finish,
    Resubmit,
    Stop(AsyncGrowthStatus<F>),
}

impl<'a, S: AsyncStore, P: WakerPort<Q>, const Q: usize, D: Delegation>
    AsyncWorker<'a, S, P, Q, D>
{
    pub fn id(&self) -> Option<usize> {
        self.id
    }
    pub fn delegation_enabled(&self) -> bool {
        self.id.is_some() && self.engine.can_delegate() && self.selector.enabled()
    }

    fn prepare<C: AsyncCall<S>>(&self, call: C) -> Result<Prepared<S::Request>, AsyncError> {
        call.prepare(self.engine.domain())
            .map_err(|_| AsyncError::ForeignStore)
    }

    async fn issue<C: AsyncCall<S>>(
        &mut self,
        packet: Prepared<S::Request>,
    ) -> Result<Request<RunReport<C::Output, S::Failure>>, AsyncError> {
        let request = self.issue_prepared(packet, true).await?;
        let (report, role) = request.report;
        Ok(Request {
            report: (report.map(C::decode), role),
            retry: request.retry,
        })
    }

    /// Bind owned packets once for all submissions on this domain.
    #[doc(hidden)]
    pub fn domain(&self) -> &'a Domain<S> {
        self.engine.domain()
    }

    /// Stop before any further submission after a peer unwinds.
    #[doc(hidden)]
    pub fn poisoned(&self) -> bool {
        self.engine.failed()
    }

    /// Access the issuer's scratch between submissions.
    #[doc(hidden)]
    pub fn context_mut(&mut self) -> &mut S::Context {
        &mut self.context
    }

    /// Whether the last submission was handed back before any peer attempt.
    #[doc(hidden)]
    pub fn last_not_started(&self) -> bool {
        self.last_not_started
    }

    /// Submit a packet prepared for this domain. A capacity restriction can
    /// disable delegation without bypassing the issuer's participation history.
    #[doc(hidden)]
    pub async fn issue_prepared(
        &mut self,
        packet: Prepared<S::Request>,
        allow_delegation: bool,
    ) -> Result<Request<RunReport<S::Reply, S::Failure>>, AsyncError> {
        self.last_not_started = false;
        // A dropped member left its old ID with the in-flight request.
        if self.registered && self.id.is_none() {
            self.id = self.engine.register().map_err(|_| AsyncError::Poisoned)?;
        }
        let participate = allow_delegation && self.delegation_enabled();
        let (request, role, not_started) = self
            .engine
            .issue(&mut self.id, &mut self.context, packet, participate)
            .await?;
        self.last_not_started = not_started;
        self.selector.observe(&request.report, role);
        Ok(Request {
            report: (request.report, role),
            retry: request.retry,
        })
    }

    /// Run one bounded request. An unmet condition returns WouldBlock.
    pub async fn run_report_async<C: AsyncCall<S>>(
        &mut self,
        call: C,
    ) -> Result<RunReport<C::Output, S::Failure>, AsyncError> {
        let packet = self.prepare(call)?;
        Ok(self.issue::<C>(packet).await?.report)
    }

    /// Submit lazily. Each condition recheck gets a fresh attempt budget.
    pub async fn run_async<C, W, const N: usize>(
        &mut self,
        call: C,
        wait: WaitPolicy,
    ) -> Result<WaitReport<RunReport<C::Output, S::Failure>>, AsyncError>
    where
        C: AsyncCall<S>,
        W: WakerPort<N>,
        S: AsyncWaitStore<W, N>,
    {
        let (user, _, _, _) = self.drive(call, wait, |_, _| Action::<()>::Finish).await?;
        Ok(user)
    }

    /// Handle verified shortages on the issuer, never on the leader.
    /// No await separates reserve, preparation, publication or rollback.
    pub async fn run_with_growth_async<C, W, const N: usize, const R: usize, const L: usize, H>(
        &mut self,
        call: C,
        manager: &mut S::Manager<R, L>,
        growth: GrowthPolicy,
        wait: WaitPolicy,
    ) -> Result<AsyncGrowthRun<C::Output, S::Failure, S::GrowthFailure<'a>>, AsyncError>
    where
        C: AsyncCall<S>,
        W: WakerPort<N>,
        S: AsyncWaitStore<W, N> + AsyncGrowthStore<Shortage = H, Failure = GrowableError<H>>,
        H: Copy + Send + Into<stm::SegmentedError>,
    {
        let mut additions = 0;
        let mut management_counts = AsyncCounts::default();
        let store = self.engine.store();
        let (user, status, user_counts, resubmissions) = self
            .drive(call, wait, |error, resubmissions| {
                let GrowableError::PoolExhausted(shortage) = error else {
                    return Action::Finish;
                };
                if resubmissions == growth.max_resubmissions {
                    return Action::Stop(AsyncGrowthStatus::ResubmissionLimit);
                }
                let step =
                    store.grow_once::<R, L>(*shortage, manager, additions < growth.max_additions);
                management_counts.attempts += step.attempts;
                management_counts.conflicts += step.conflicts;
                match step.result {
                    Ok(added) => {
                        additions += u32::from(added);
                        Action::Resubmit
                    }
                    Err(failure) => Action::Stop(AsyncGrowthStatus::Failure(failure)),
                }
            })
            .await?;
        Ok(AsyncGrowthRun {
            user,
            status,
            user_counts,
            management_counts,
            additions,
            resubmissions,
        })
    }

    async fn drive<C, W, const N: usize, F>(
        &mut self,
        call: C,
        wait: WaitPolicy,
        mut manage: impl FnMut(&S::Failure, u32) -> Action<F>,
    ) -> Result<
        (
            WaitReport<RunReport<C::Output, S::Failure>>,
            AsyncGrowthStatus<F>,
            AsyncCounts,
            u32,
        ),
        AsyncError,
    >
    where
        C: AsyncCall<S>,
        W: WakerPort<N>,
        S: AsyncWaitStore<W, N>,
    {
        let packet = self.prepare(call)?;
        let engine = self.engine;
        let registry = engine.store().registry();
        let mut waiting = RetryWait::new(registry);
        let mut user = WaitReport {
            last: None,
            error: None,
            stats: WaitStats::default(),
        };
        let mut totals = AsyncCounts::default();
        let mut growth_count = 0;
        let mut after_growth = false;
        let status = loop {
            if engine.failed() {
                return Err(AsyncError::Poisoned);
            }
            if registry.is_closed() {
                user.error = Some(WaitError::Maintenance);
                break AsyncGrowthStatus::Complete;
            }
            let request = self.issue::<C>(packet).await?;
            let report = &request.report.0;
            // Closing during the preflight check can reject even an
            // initial request. Count only resubmissions that entered begin.
            if report.attempts == 0 && registry.is_closed() {
                user.error = Some(WaitError::Maintenance);
                break AsyncGrowthStatus::Complete;
            }
            let first = user.last.is_none();
            if !first {
                if after_growth {
                    growth_count += 1;
                } else {
                    user.stats.resubmissions += 1;
                }
            }
            totals.attempts += u128::from(report.attempts);
            totals.conflicts += u128::from(report.conflicts);
            let stats = &mut user.stats;
            stats.saturated |= totals.attempts > u128::from(u64::MAX);
            stats.attempts = totals.attempts.min(u128::from(u64::MAX)) as u64;
            stats.conflicts = totals.conflicts.min(u128::from(u64::MAX)) as u64;
            let failure = report.result.as_ref().err().copied();
            user.last = Some(request.report);
            let Some(error) = failure else {
                break AsyncGrowthStatus::Complete;
            };
            // A leader may observe closure after our initial conflict.
            // Never turn a committed success into a maintenance failure.
            if registry.is_closed() {
                user.error = Some(WaitError::Maintenance);
                break AsyncGrowthStatus::Complete;
            }
            if let Some(deps) = request.retry {
                stats.retries += 1;
                let next = if deps == Access::Empty {
                    Err(WaitError::EmptyReadSet)
                } else if stats.resubmissions == wait.limit() {
                    Err(WaitError::ResubmissionLimit)
                } else {
                    waiting
                        .recheck(deps, stats, first, || engine.failed())
                        .await
                };
                if engine.failed() {
                    return Err(AsyncError::Poisoned);
                }
                if let Err(reason) = next {
                    user.error = Some(reason);
                    break AsyncGrowthStatus::Complete;
                }
                after_growth = false;
            } else {
                if let Err(reason) = waiting.finish() {
                    user.error = Some(reason);
                    break AsyncGrowthStatus::Complete;
                }
                match manage(&error, growth_count) {
                    Action::Finish => break AsyncGrowthStatus::Complete,
                    Action::Stop(status) => break status,
                    Action::Resubmit => after_growth = true,
                }
                // Yield once before a growth resubmission. No reservation
                // or borrowed segment survives this point.
                let mut yielded = false;
                poll_fn(|cx| {
                    if yielded {
                        return Poll::Ready(());
                    }
                    yielded = true;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                })
                .await;
            }
        };
        Ok((user, status, totals, growth_count))
    }
}
