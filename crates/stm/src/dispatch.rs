//! Backend-independent bridge between generated store calls and host
//! schedulers. Synchronous requests borrow the store. Asynchronous requests
//! carry owned data and a checked domain ID. Neither requires a host runtime
//! or allocation in generated code.

use crate::{Backend, Error, Policy, containers};

mod asynchronous;
pub use asynchronous::{AsyncCall, AsyncHook, AsyncStore, AsyncWaitStore, Domain, rejected};

/// Issuer-visible outcome, including a final conflict in both counters.
#[must_use = "check the report's result to determine whether the transaction committed"]
#[derive(Debug, Eq, PartialEq)]
pub struct Report<T, E = Error> {
    pub result: Result<T, E>,
    /// All calls to `begin`, including failed starts.
    pub attempts: u32,
    /// All conflicts, including the one that exhausted the attempt limit.
    pub conflicts: u32,
}

impl<T, E> Report<T, E> {
    /// Transform a committed value without changing failure or attempt accounting.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Report<U, E> {
        Report {
            result: self.result.map(f),
            attempts: self.attempts,
            conflicts: self.conflicts,
        }
    }
}

/// The only failure that permits a dispatcher to try the remaining budget.
pub trait Failure: Copy + Send + From<Error> {
    fn is_retry_limit(&self) -> bool;

    /// Whether the failed attempt reached a backend that reset its hint.
    fn can_route_by_conflict(&self) -> bool {
        true
    }
}

impl Failure for Error {
    fn is_retry_limit(&self) -> bool {
        matches!(self, Self::RetryLimit { .. })
    }
}

/// Terminal failure of a dispatched fixed `pub shared` transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SharedError {
    /// Includes pre-execution rejection, explicit abort and condition waits.
    Stm(Error),
    /// A container-specific failure, such as an empty or full queue.
    Container(containers::Failure),
}

impl From<Error> for SharedError {
    fn from(error: Error) -> Self {
        Self::Stm(error)
    }
}

impl Failure for SharedError {
    fn is_retry_limit(&self) -> bool {
        matches!(self, Self::Stm(Error::RetryLimit { .. }))
    }
}

impl core::fmt::Display for SharedError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Stm(e) => core::fmt::Display::fmt(e, f),
            Self::Container(e) => core::fmt::Display::fmt(e, f),
        }
    }
}

impl core::error::Error for SharedError {}

/// A growable shared transaction preserves verified allocation failures.
/// The module's opaque shortage converts to [`crate::SegmentedError`] for
/// inspection, but cannot be constructed from unverified owner IDs or counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrowableError<S> {
    Shared(SharedError),
    PoolExhausted(S),
}

impl<S> From<Error> for GrowableError<S> {
    fn from(error: Error) -> Self {
        Self::Shared(error.into())
    }
}

impl<S: Copy + Send> Failure for GrowableError<S> {
    fn is_retry_limit(&self) -> bool {
        matches!(self, Self::Shared(e) if e.is_retry_limit())
    }

    fn can_route_by_conflict(&self) -> bool {
        // A table pin can fail before the backend touches its scratch.
        !matches!(
            self,
            Self::Shared(SharedError::Stm(Error::RetryLimit {
                last: crate::ConflictReason::Begin,
            }))
        )
    }
}

impl<S> core::fmt::Display for GrowableError<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Shared(e) => core::fmt::Display::fmt(e, f),
            Self::PoolExhausted(_) => f.write_str("pool exhausted"),
        }
    }
}

impl<S: core::fmt::Debug> core::error::Error for GrowableError<S> {}

/// Final dispatched request in a growth run. Each resubmission has a fresh
/// attempt budget and can independently participate in delegation.
#[must_use]
#[derive(Debug, Eq, PartialEq)]
pub struct GrowthReport<T, S, Role> {
    pub result: Result<T, GrowableError<S>>,
    pub attempts: u32,
    pub conflicts: u32,
    pub role: Role,
}

impl<T, S: Copy + Into<crate::SegmentedError>, Role> crate::segmented::UserReport
    for GrowthReport<T, S, Role>
{
    fn counts(&self) -> (u32, u32) {
        (self.attempts, self.conflicts)
    }
    fn shortage(&self) -> Option<crate::SegmentedError> {
        match self.result {
            Err(GrowableError::PoolExhausted(s)) => Some(s.into()),
            _ => None,
        }
    }
}

/// Generated bridge to the private owner. Only an actual empty-pool
/// response can supply the module-specific shortage required by this API.
#[doc(hidden)]
pub trait GrowthStore: Copy {
    type Shortage: Copy + Send + Into<crate::SegmentedError>;
    type Manager<const R: usize, const W: usize>;
    type Output<T, Role>;
    fn submit<T, Role, const R: usize, const W: usize>(
        self,
        request: impl FnMut() -> GrowthReport<T, Self::Shortage, Role>,
        manager: &mut Self::Manager<R, W>,
        growth: crate::segmented::GrowthPolicy,
    ) -> Self::Output<T, Role>;
}

/// A module's dispatch table, implemented on a borrowed generated store.
pub trait Store: Sync {
    type Backend: Backend;
    type Failure: Failure;
    /// Worker-local scratch for any dispatchable transaction in this module.
    /// Size the worker stack for the largest verified read and write bounds,
    /// even if a smaller instruction budget is selected at run time.
    type Context: Send;
    type Request: Copy + Send;
    type Reply: Copy + Send;

    /// Number of physical scheduling slots, or one for read-only modules.
    fn key_count(&self) -> usize;
    fn context(&self) -> Self::Context;
    /// Optional physical slot of a conflict, invalidated by the next begin.
    fn conflict_slot(cx: &Self::Context) -> Option<usize>;
    /// Whether a leader's scratch can service this peer without growing.
    /// This check must not start an attempt. On refusal the issuer retains
    /// its remaining budget and checks admission again through `run`.
    fn can_execute(_cx: &Self::Context, _request: Self::Request) -> bool {
        true
    }
    /// Run an immutable packet with the supplied policy.
    /// Check store identity and admission before starting any attempt.
    fn run(
        &self,
        cx: &mut Self::Context,
        request: Self::Request,
        policy: Policy,
    ) -> Report<Self::Reply, Self::Failure>;
}

/// Conversion between a typed call and the module's common mailbox types.
pub trait BoundCall<S: Store> {
    type Output;

    /// Reject calls bound to a different store before entering the scheduler.
    fn prepare(self, store: &S) -> Result<Prepared<S::Request>, Error>;
    /// Decode only the reply corresponding to this call, after commit.
    fn decode(output: S::Reply) -> Self::Output;
}

/// The immutable input and its scheduling hints. Unused keys are out of range.
/// These lane indices cannot construct handles or authorize a cell access.
#[derive(Clone, Copy)]
pub struct Prepared<R> {
    pub request: R,
    pub write_bound: u32,
    pub keys: [usize; 3],
}

impl<R> Prepared<R> {
    /// The compiler supplies direct write destinations in reverse instruction
    /// order. Keep the last three distinct slots in order of last occurrence.
    pub fn new(request: R, write_bound: u32, slots: &[usize]) -> Self {
        let mut keys = [usize::MAX; 3];
        let mut count = 0;
        if write_bound != 0 {
            for &slot in slots {
                if !keys.contains(&slot) {
                    keys[count] = slot;
                    count += 1;
                    if count == keys.len() {
                        break;
                    }
                }
            }
            keys[..count].reverse();
        }
        Self {
            request,
            write_bound,
            keys,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_preserve_last_occurrence_order_across_aliases() {
        let keys = |bound, slots: &[usize]| Prepared::new((), bound, slots).keys;
        assert_eq!(keys(4, &[7, 6, 5, 4]), [5, 6, 7]);
        assert_eq!(keys(4, &[7, 6, 7, 4]), [4, 6, 7]);
        assert_eq!(keys(2, &[0, 0]), [0, usize::MAX, usize::MAX]);
        assert_eq!(keys(1, &[]), [usize::MAX; 3]);
        assert_eq!(keys(0, &[1]), [usize::MAX; 3]);
    }
}
