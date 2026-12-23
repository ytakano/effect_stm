use crate::{Adapter, ConfigError, K3, Role, Selector, Worker};
use std::{fmt, marker::PhantomData};
use stm::{
    Backend, Error, Policy, Report,
    dispatch::{BoundCall, Prepared, Store},
};

/// Entry point for automatic delegation of generated fixed-store calls.
pub struct Runtime;

/// Use the worker-local [uniform selector](Selector::uniform).
pub struct Uniform;

/// Probe the first conflict slot and up to three generated write destinations.
pub struct MultiKeyK3;

/// Select a backend, selector and delegation strategy before binding a store.
#[must_use]
pub struct RuntimeBuilder<B = (), Selection = (), Delegation = ()> {
    workers: usize,
    max_attempts: u32,
    choices: PhantomData<(B, Selection, Delegation)>,
}

impl Runtime {
    /// Start with one worker and one attempt per request. Set a higher
    /// attempt limit to allow delegation after the initial conflict.
    pub fn builder() -> RuntimeBuilder {
        RuntimeBuilder {
            workers: 1,
            max_attempts: 1,
            choices: PhantomData,
        }
    }
}

impl<B, S, D> RuntimeBuilder<B, S, D> {
    fn with_choices<X, Y, Z>(self) -> RuntimeBuilder<X, Y, Z> {
        RuntimeBuilder {
            workers: self.workers,
            max_attempts: self.max_attempts,
            choices: PhantomData,
        }
    }

    /// Require a store using this backend.
    pub fn backend<T: Backend>(self) -> RuntimeBuilder<T, S, D> {
        self.with_choices()
    }

    /// Choose how each worker decides whether to participate.
    pub fn selector(self, _: Uniform) -> RuntimeBuilder<B, Uniform, D> {
        self.with_choices()
    }

    /// Choose how to route eligible updates after their first conflict.
    pub fn delegation(self, _: MultiKeyK3) -> RuntimeBuilder<B, S, MultiKeyK3> {
        self.with_choices()
    }

    /// Set the number of worker IDs available for simultaneous use.
    pub fn workers(mut self, workers: usize) -> Self {
        self.workers = workers;
        self
    }

    /// Set the shared attempt limit, including each request's first attempt.
    pub fn max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts;
        self
    }
}

impl<B: Backend> RuntimeBuilder<B, Uniform, MultiKeyK3> {
    /// Bind one generated store reference and allocate its lanes and mailboxes.
    pub fn build<S: Store<B>>(self, store: S) -> Result<BoundRuntime<B, S>, ConfigError> {
        let keys = store.key_count();
        // K3 requires a nonempty lane table even when no handoff is possible.
        let keys = if self.workers == 1 || self.max_attempts == 1 {
            keys.min(1)
        } else {
            keys
        };
        let adapter = Generated {
            store,
            backend: PhantomData,
        };
        Ok(BoundRuntime {
            group: K3::new(adapter, self.workers, keys, self.max_attempts)?,
        })
    }
}

struct Generated<B, S> {
    store: S,
    backend: PhantomData<B>,
}

impl<B: Backend, S: Store<B>> Adapter for Generated<B, S> {
    type Request = Prepared<S::Request>;
    type Output = S::Reply;
    type Context = S::Context;

    fn key(&self, request: Self::Request) -> Option<usize> {
        (request.write_bound > 0 && request.keys[0] != usize::MAX).then_some(request.keys[0])
    }

    fn alternate_keys(&self, request: Self::Request) -> Option<[usize; 3]> {
        Some(request.keys)
    }

    fn conflict_key(&self, cx: &Self::Context, _: Self::Request) -> Option<usize> {
        S::conflict_slot(cx)
    }

    fn run(
        &self,
        cx: &mut Self::Context,
        request: Self::Request,
        policy: Policy,
    ) -> Report<Self::Output> {
        self.store.run(cx, request.request, policy)
    }
}

/// A shared K3 group bound to a generated store reference.
pub struct BoundRuntime<B: Backend, S: Store<B>> {
    group: K3<Generated<B, S>>,
}

impl<B: Backend, S: Store<B>> BoundRuntime<B, S> {
    /// Claim a unique ID with fresh scratch and direct execution enabled.
    /// Dropping the handle discards its selector history and releases the ID
    /// for reuse if the group is healthy.
    pub fn worker(&self, id: usize) -> Result<RuntimeWorker<'_, B, S>, WorkerError> {
        let worker = self.group.claim(id)?;
        Ok(RuntimeWorker {
            context: self.group.adapter.store.context(),
            selector: Selector::uniform(),
            worker,
        })
    }
}

/// Exclusive issuing handle with per-worker STM scratch and selector history.
pub struct RuntimeWorker<'a, B: Backend, S: Store<B>> {
    context: S::Context,
    selector: Selector,
    worker: Worker<'a, Generated<B, S>>,
}

impl<B: Backend, S: Store<B>> RuntimeWorker<'_, B, S> {
    /// The worker ID in this runtime.
    pub fn id(&self) -> usize {
        self.worker.id()
    }

    /// Whether the next eligible request can participate in delegation.
    pub fn delegation_enabled(&self) -> bool {
        self.selector.enabled() && self.worker.group.limit > 1 && self.worker.group.slots.len() > 1
    }

    /// Return the typed committed value or the terminal error.
    pub fn run<C: BoundCall<B, S>>(&mut self, call: C) -> Result<C::Output, Error> {
        self.run_report(call)?.0.result
    }

    /// Return the typed outcome, attempt counts and delegation role.
    /// A call rejected before execution (such as a foreign store) returns
    /// an outer error without advancing the selector. All completed requests,
    /// including reads and transaction failures, advance it exactly once.
    pub fn run_report<C: BoundCall<B, S>>(
        &mut self,
        call: C,
    ) -> Result<(Report<C::Output>, Role), Error> {
        let request = call.prepare(&self.worker.group.adapter.store)?;
        let participate = self.delegation_enabled();
        let (report, role) = self.worker.run(&mut self.context, request, participate);
        self.selector.observe(request.write_bound, &report, role);
        Ok((report.map(C::decode), role))
    }
}

/// Why a worker ID could not be acquired.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerError {
    /// The requested ID is at least the configured worker count.
    OutOfRange,
    /// Another live handle owns the ID.
    InUse,
    /// A panic during execution invalidated the group.
    Poisoned,
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OutOfRange => "worker ID out of range",
            Self::InUse => "worker ID already in use",
            Self::Poisoned => "K3 group poisoned",
        })
    }
}

impl std::error::Error for WorkerError {}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Workers => "worker count must be between 1 and 65535",
            Self::Keys => "at least one recruitment lane is required",
            Self::Attempts => "the attempt limit must be positive",
            Self::Capacity => "could not reserve K3 storage",
        })
    }
}

impl std::error::Error for ConfigError {}

#[cfg(test)]
mod tests;
