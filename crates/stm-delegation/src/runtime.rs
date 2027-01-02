use crate::{Adapter, BatchLayout, ConfigError, Group, RunReport, Selector, Worker, WorkerError};
use stm::{
    Error, Policy,
    dispatch::{BoundCall, GrowableError, GrowthReport, GrowthStore, Prepared, Report, Store},
};

/// Use the issuing worker's recent completions to enter and leave delegation.
#[derive(Clone, Copy, Debug, Default)]
pub struct AdaptiveParticipation;

/// Choose the candidate set to probe after an initial conflict.
pub trait Delegation: Sync {
    /// Whether to probe generated write destinations in addition to the primary.
    const MULTI_KEY: bool;
}

/// Probe the primary and up to three generated write destinations.
#[derive(Clone, Copy, Debug, Default)]
pub struct MultiKeyDelegation;

impl Delegation for MultiKeyDelegation {
    const MULTI_KEY: bool = true;
}

/// Use only the conflict hint, or the first candidate if the hint is absent.
#[derive(Clone, Copy, Debug, Default)]
pub struct SingleKeyDelegation;

impl Delegation for SingleKeyDelegation {
    const MULTI_KEY: bool = false;
}

/// Shared coordination and policy for a borrowed, generated store.
/// Workers start in direct mode. A successful handoff depends on continued
/// progress by the leader. The attempt limit cannot bound the wait for a reply.
/// Without `std`, sharing a runtime between threads also requires the
/// store's request, reply and failure types to be `Sync`.
pub struct Runtime<S: Store, P = AdaptiveParticipation, D: Delegation = MultiKeyDelegation> {
    group: Group<Generated<S, D>, S::Failure>,
    participation: P,
}

/// Configure delegation for one store. The attempt limit is required.
#[must_use]
pub struct RuntimeBuilder<S, D = MultiKeyDelegation> {
    store: S,
    participation: AdaptiveParticipation,
    delegation: D,
    max_delegates: usize,
    max_attempts: u32,
    budget: u32,
    yield_hook: Option<fn()>,
}

impl<S: Store> Runtime<S> {
    /// Start with adaptive participation, multi-key admission, at most 255
    /// delegates and a budget of 256 instructions per attempt.
    pub fn builder(store: S) -> RuntimeBuilder<S> {
        RuntimeBuilder {
            store,
            participation: AdaptiveParticipation,
            delegation: MultiKeyDelegation,
            max_delegates: 255,
            max_attempts: 0,
            budget: Policy::max_attempts(1).unwrap().instruction_budget(),
            yield_hook: None,
        }
    }
}

impl<S: Store, D: Delegation> RuntimeBuilder<S, D> {
    /// Choose the policy that initializes each issuer's participation history.
    pub fn participation(mut self, policy: AdaptiveParticipation) -> Self {
        self.participation = policy;
        self
    }

    /// Choose the keys probed after an initial conflict.
    pub fn delegation<T: Delegation>(self, delegation: T) -> RuntimeBuilder<S, T> {
        RuntimeBuilder {
            store: self.store,
            participation: self.participation,
            delegation,
            max_delegates: self.max_delegates,
            max_attempts: self.max_attempts,
            budget: self.budget,
            yield_hook: self.yield_hook,
        }
    }

    /// Maximum simultaneous registrations, including leaders, in 1..=65,535.
    /// Additional workers execute directly for the lifetime of their handle.
    pub fn max_delegates(mut self, capacity: usize) -> Self {
        self.max_delegates = capacity;
        self
    }

    /// Set a positive attempt limit including each request's first attempt.
    pub fn max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts;
        self
    }

    /// Set the instruction budget for every attempt, including delegated ones.
    pub fn instruction_budget(mut self, budget: u32) -> Self {
        self.budget = budget;
        self
    }

    /// Yield after every 32 unsuccessful reply polls. With `std`, the default
    /// is `std::thread::yield_now`. Without `std`, an explicit hook is required
    /// when both the delegate capacity and attempt limit exceed one.
    /// See [`Group::with_yield_hook`] for progress and panic requirements.
    pub fn yield_hook(mut self, hook: fn()) -> Self {
        self.yield_hook = Some(hook);
        self
    }

    /// Validate the configuration and reserve initial coordination storage.
    /// Returns [`ConfigError::MissingYieldHook`] if [`Self::yield_hook`] was
    /// required but omitted.
    pub fn build(self) -> Result<Runtime<S, AdaptiveParticipation, D>, ConfigError> {
        let mut keys = self.store.key_count();
        if self.max_delegates == 1 || self.max_attempts == 1 {
            keys = keys.min(1);
        }
        let adapter = Generated {
            store: self.store,
            _delegation: self.delegation,
        };
        let group = Group::new_with_slots(
            adapter,
            self.max_delegates,
            keys,
            self.max_attempts,
            self.yield_hook,
            crate::allocate,
        )?
        .with_instruction_budget(self.budget);
        Ok(Runtime {
            group,
            participation: self.participation,
        })
    }
}

struct Generated<S, D> {
    store: S,
    _delegation: D,
}

impl<S: Store, D: Delegation> Adapter<S::Failure> for Generated<S, D> {
    type Request = Prepared<S::Request>;
    type Output = S::Reply;
    type Context = S::Context;

    fn key(&self, request: Self::Request) -> Option<usize> {
        (request.write_bound > 0 && request.keys[0] != usize::MAX).then_some(request.keys[0])
    }

    fn alternate_keys(&self, request: Self::Request) -> Option<[usize; 3]> {
        D::MULTI_KEY.then_some(request.keys)
    }

    fn conflict_key(&self, cx: &Self::Context, _: Self::Request) -> Option<usize> {
        S::conflict_slot(cx)
    }

    fn can_execute(&self, cx: &Self::Context, request: Self::Request) -> bool {
        S::can_execute(cx, request.request)
    }

    fn run(
        &self,
        cx: &mut Self::Context,
        request: Self::Request,
        policy: Policy,
    ) -> Report<Self::Output, S::Failure> {
        self.store.run(cx, request.request, policy)
    }
}

impl<S: Store, D: Delegation> Runtime<S, AdaptiveParticipation, D> {
    /// Create an issuing handle with fresh STM scratch and participation history.
    /// Call once per worker, outside the request loop.
    ///
    /// Generated contexts reserve the largest static read and write bounds
    /// across the module's eligible transactions, even for a short call or
    /// a small instruction budget. Check [`Self::worker_bytes`] before
    /// registration. Large contexts can overflow a thread's stack during
    /// construction, including for workers that will only execute directly.
    pub fn worker(&self) -> Result<RuntimeWorker<'_, S, D>, WorkerError> {
        let worker = self.group.worker()?;
        Ok(RuntimeWorker {
            context: self.group.adapter.store.context(),
            selector: self.participation.selector(),
            worker,
        })
    }

    /// Inline size in bytes of one issuing handle, including its STM context.
    /// This query does not construct a worker or allocate a mailbox.
    ///
    /// A single large transaction can make every worker several MiB in size.
    /// Consider moving oversized transactions to a separate module or using
    /// `std::thread::Builder::stack_size` on the host. Allow additional stack space for
    /// construction, moves, and temporary storage during calls. This size
    /// excludes those costs and the coordinator's [`Self::allocated_bytes`].
    pub fn worker_bytes(&self) -> usize {
        size_of::<RuntimeWorker<'_, S, D>>()
    }

    /// The ID packing and batch capacity for this runtime.
    pub fn batch_layout(&self) -> BatchLayout {
        self.group.batch_layout()
    }

    /// Coordinator heap bytes, including all allocated mailboxes.
    /// See [`Group::allocated_bytes`] for exclusions and locking.
    pub fn allocated_bytes(&self) -> usize {
        self.group.allocated_bytes()
    }
}

/// Exclusive synchronous issuer with private scratch and participation history.
pub struct RuntimeWorker<'a, S: Store, D: Delegation = MultiKeyDelegation> {
    context: S::Context,
    selector: Selector,
    worker: Worker<'a, Generated<S, D>, S::Failure>,
}

impl<S: Store, D: Delegation> RuntimeWorker<'_, S, D> {
    /// Registration ID, or `None` for a direct-only worker. See [`Group::worker`].
    pub fn id(&self) -> Option<usize> {
        self.worker.id()
    }

    /// Whether the next eligible request can participate in delegation.
    pub fn delegation_enabled(&self) -> bool {
        self.selector.enabled() && self.worker.can_delegate()
    }

    /// Enable reply timing for subsequent calls on this worker (default on).
    /// Disable it before unsampled calls to avoid reading the host clock.
    #[cfg(feature = "wait-timing")]
    pub fn set_reply_timing(&mut self, enabled: bool) {
        self.worker.time_reply = enabled;
    }

    /// Diagnostic interval from completed admission through receipt and
    /// retry accounting, before updating participation or decoding the reply.
    /// Present only for a member's most recent completed request. A rejected
    /// foreign call leaves the previous observation unchanged.
    #[cfg(feature = "wait-timing")]
    pub fn last_reply_wait(&self) -> Option<std::time::Duration> {
        self.worker.reply_wait
    }

    /// Outcome of the last attempt to append to an additional lane.
    /// None if no such CAS was attempted, including a primary-key join.
    /// Like reply timing, foreign calls leave this observation unchanged.
    #[cfg(feature = "wait-timing")]
    pub fn last_alternate_join(&self) -> Option<bool> {
        self.worker.alternate
    }

    /// Whether this worker's last issued call had delegation enabled and
    /// a valid lane key, even if the first attempt succeeded. Initially
    /// false. A rejected foreign call leaves this observation unchanged.
    #[cfg(feature = "wait-timing")]
    pub fn last_call_eligible(&self) -> bool {
        self.worker.last_call_eligible
    }

    /// Return the committed value or the store-specific terminal error.
    /// Preparation errors are converted from [`Error`] into that same type.
    ///
    /// # Panics
    /// A poisoned group can panic as described by [`Worker::run`].
    pub fn run<C: BoundCall<S>>(&mut self, call: C) -> Result<C::Output, S::Failure> {
        self.run_report(call)?.0.result
    }

    /// Return the typed report and role. A foreign call returns an outer
    /// error. Neither that error nor a zero-attempt report changes history.
    /// Each completed request, including a read or transaction failure,
    /// advances history exactly once.
    ///
    /// # Panics
    /// A poisoned group can panic as described by [`Worker::run`].
    pub fn run_report<C: BoundCall<S>>(
        &mut self,
        call: C,
    ) -> Result<RunReport<C::Output, S::Failure>, Error> {
        let request = call.prepare(&self.worker.group.adapter.store)?;
        Ok(self.issue::<C>(request))
    }

    fn issue<C: BoundCall<S>>(
        &mut self,
        request: Prepared<S::Request>,
    ) -> RunReport<C::Output, S::Failure> {
        let (report, role) = self.issue_prepared(request, true);
        (report.map(C::decode), role)
    }

    /// Access the issuer's scratch between submissions.
    #[doc(hidden)]
    pub fn context_mut(&mut self) -> &mut S::Context {
        &mut self.context
    }

    /// Borrow the store used to prepare packets for this worker.
    #[doc(hidden)]
    pub fn store(&self) -> &S {
        &self.worker.group.adapter.store
    }

    /// Whether the last submission was handed back before any peer attempt.
    #[doc(hidden)]
    pub fn last_not_started(&self) -> bool {
        self.worker.last_not_started
    }

    /// Submit a packet prepared for this store. A capacity restriction can
    /// disable delegation without bypassing the issuer's participation history.
    #[doc(hidden)]
    pub fn issue_prepared(
        &mut self,
        packet: Prepared<S::Request>,
        allow_delegation: bool,
    ) -> RunReport<S::Reply, S::Failure> {
        let participate = allow_delegation && self.delegation_enabled();
        let (report, role) = self.worker.run(&mut self.context, packet, participate);
        self.selector.observe(&report, role);
        (report, role)
    }
}

impl<S, D: Delegation> RuntimeWorker<'_, S, D>
where
    S: GrowthStore + Store<Failure = GrowableError<S::Shortage>>,
{
    /// Dispatch a bound call and manage any verified shortage on the issuer.
    /// Only the immutable packet is shared. Each fresh submission accounts
    /// for its own participation, including any initial failed attempt.
    pub fn run_with_growth<C: BoundCall<S>, const R: usize, const W: usize>(
        &mut self,
        call: C,
        manager: &mut S::Manager<R, W>,
        growth: stm::segmented::GrowthPolicy,
    ) -> Result<S::Output<C::Output, crate::Role>, Error> {
        let store = self.worker.group.adapter.store;
        let request = call.prepare(&store)?;
        Ok(store.submit::<_, _, R, W>(
            || {
                let (report, role) = self.issue::<C>(request);
                GrowthReport {
                    result: report.result,
                    attempts: report.attempts,
                    conflicts: report.conflicts,
                    role,
                }
            },
            manager,
            growth,
        ))
    }
}

#[cfg(test)]
pub(super) mod handoff;
#[cfg(test)]
mod tests;
