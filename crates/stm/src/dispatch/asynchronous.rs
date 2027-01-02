use super::{Backend, Error, Failure, Policy, Prepared, Report};
use crate::retry::{Access, Admission, Request};
use crate::{NoWait, Notify, WaitRegistry};
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::{WaitPort, WakerPort};

/// An owned store and its stable identity for scheduling owned packets.
///
/// Moving a domain preserves its ID. Extracting the store retires the ID,
/// even if a new domain occupies the same address. The counter is only used
/// during domain construction. Direct and synchronous stores need no ID.
pub struct Domain<S> {
    store: S,
    id: u64,
}

impl<S> Domain<S> {
    /// Returns None on exhaustion. Never reuses a retired ID.
    pub fn new(store: S) -> Option<Self> {
        #[cfg(not(target_has_atomic = "64"))]
        use core::sync::atomic::AtomicU32 as Counter;
        #[cfg(target_has_atomic = "64")]
        use core::sync::atomic::AtomicU64 as Counter;
        static NEXT: Counter = Counter::new(0);
        let id = NEXT.try_update(SeqCst, SeqCst, |n| n.checked_add(1)).ok()?;
        #[cfg(not(target_has_atomic = "64"))]
        let id = u64::from(id);
        Some(Self { store, id })
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    pub fn into_store(self) -> S {
        self.store
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

/// Generated dispatch table for requests that can outlive the issuing task.
pub trait AsyncStore: Sync + Sized {
    type Backend: Backend;
    type Failure: Failure;
    type Context: Send;
    type Request: Copy + Send + Sync;
    type Reply: Copy + Send + Sync;

    fn key_count(&self) -> usize;
    fn context(&self) -> Self::Context;
    fn conflict_slot(cx: &Self::Context) -> Option<usize>;
    /// Check the leader's scratch before starting a peer's first attempt.
    /// Refusal returns execution to the issuer, which checks admission
    /// again through `request`. Never start an attempt during this check.
    fn can_execute(_cx: &Self::Context, _request: Self::Request) -> bool {
        true
    }
    /// Check domain identity and admission before the first attempt.
    /// Only explicit condition waits on a waiting store carry dependencies.
    fn request(
        domain: &Domain<Self>,
        cx: &mut Self::Context,
        request: Self::Request,
        policy: Policy,
    ) -> Request<Report<Self::Reply, Self::Failure>>;
    /// Wake condition waiters when the dispatcher can no longer make progress.
    fn wake_all(&self) {}
}

/// Consume a binding while the issuer still has access to its store.
pub trait AsyncCall<S: AsyncStore> {
    type Output;
    fn prepare(self, domain: &Domain<S>) -> Result<Prepared<S::Request>, Error>;
    fn decode(output: S::Reply) -> Self::Output;
}

/// A generated store with a port that supports asynchronous waiting.
pub trait AsyncWaitStore<P: WakerPort<Q>, const Q: usize>: AsyncStore {
    fn registry(&self) -> &WaitRegistry<P, Q>;
}

/// Conversion for the two generated notification policies.
#[doc(hidden)]
pub trait AsyncHook: Admission + Notify {
    fn access(retry: Option<Self::Dependency>) -> Option<Access>;
}

impl AsyncHook for NoWait {
    fn access(_: Option<bool>) -> Option<Access> {
        None
    }
}

impl<P: WaitPort<Q>, const Q: usize> AsyncHook for WaitRegistry<P, Q> {
    fn access(retry: Option<Access>) -> Option<Access> {
        retry
    }
}

#[doc(hidden)]
pub fn rejected<T, E: Failure>(error: Error) -> Request<Report<T, E>> {
    Request {
        report: Report {
            result: Err(error.into()),
            attempts: 0,
            conflicts: 0,
        },
        retry: None,
    }
}
