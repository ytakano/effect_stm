//! Errors for SS-STM workers with growth, waiting or delegation.
//!
//! Use the generated module's `new()` for automatic growth. A byte limit
//! can be set with `builder().memory_budget(bytes).build()`.
//! With `std`, add `waiters(n)` to enable `worker.wait()` and
//! `worker.wait_async()`, or `delegation(n)` to share work on contention.
//!
//! A failed growth operation can return a recovery right that borrows the
//! store. Handle it before consuming the store or attempting maintenance.
//! Dropping that right does not cancel the reservation.

use crate::{__DefaultBackend, __WORKER_POLICY, Error, containers::Failure};
use core::{convert::Infallible, fmt};
use stm_alloc::{GrowthPolicy, InitError, Manager};

#[cfg(feature = "std")]
#[doc(hidden)]
pub mod delegate;
mod growth;
#[doc(hidden)]
pub use growth::*;

/// A construction or worker registration error, before any transaction starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SetupError {
    Initial(Failure),
    Init(InitError),
    BudgetOverflow,
    Logs(crate::spi::LogGrowthError),
    Manager(Error),
    #[cfg(feature = "std")]
    Wait(crate::WaitInitError),
    #[cfg(feature = "std")]
    Delegation(crate::delegation::AsyncConfigError),
    #[cfg(feature = "std")]
    Worker(crate::delegation::WorkerError),
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Initial(e) => write!(f, "invalid initial state: {e}"),
            Self::Init(e) => write!(f, "could not initialize segmented storage: {e:?}"),
            Self::Logs(error) => error.fmt(f),
            Self::BudgetOverflow => f.write_str("store byte budget overflow"),
            Self::Manager(e) => write!(f, "could not initialize the growth manager: {e}"),
            #[cfg(feature = "std")]
            Self::Wait(e) => write!(f, "could not provision waiters: {e:?}"),
            #[cfg(feature = "std")]
            Self::Delegation(e) => e.fmt(f),
            #[cfg(feature = "std")]
            Self::Worker(e) => e.fmt(f),
        }
    }
}

impl core::error::Error for SetupError {}

/// Failure of a generated worker method. For growable stores, `F` is the
/// original [growth status](stm_alloc::GrowthStatus), including any rights
/// needed to publish or cancel a reservation.
#[derive(Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ExecutionError<F = Infallible> {
    /// Input validation or direct transaction failure.
    Transaction(Failure),
    Logs(crate::spi::LogSide, crate::spi::LogGrowthError),
    /// The issuer exhausted the growth resubmission budget.
    GrowthLimit,
    /// Management failed after the user attempt had been rolled back.
    Growth(F),
    #[cfg(feature = "std")]
    Wait(crate::WaitError),
    #[cfg(feature = "std")]
    Dispatched(crate::dispatch::SharedError),
    /// A poisoned group may have committed the request. Do not resend it.
    #[cfg(feature = "std")]
    Delegation(crate::delegation::AsyncError),
    /// No completed request or wait error was reported.
    #[cfg(feature = "std")]
    MissingReport,
}

impl<F: fmt::Debug> fmt::Display for ExecutionError<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Logs(side, error) => write!(f, "{side:?} log: {error}"),
            Self::Transaction(e) => e.fmt(f),
            Self::GrowthLimit => f.write_str("growth resubmission limit reached"),
            Self::Growth(e) => write!(f, "growth failed: {e:?}"),
            #[cfg(feature = "std")]
            Self::Wait(e) => write!(f, "condition wait failed: {e:?}"),
            #[cfg(feature = "std")]
            Self::Dispatched(e) => e.fmt(f),
            #[cfg(feature = "std")]
            Self::Delegation(e) => e.fmt(f),
            #[cfg(feature = "std")]
            Self::MissingReport => f.write_str("missing transaction report"),
        }
    }
}

impl<F: fmt::Debug> core::error::Error for ExecutionError<F> {}

macro_rules! setup_error {
    ($error:ty, $variant:ident) => {
        impl From<$error> for SetupError {
            fn from(value: $error) -> Self {
                Self::$variant(value)
            }
        }
    };
}

macro_rules! execution_error {
    ($error:ty, $variant:ident) => {
        impl<F> From<$error> for ExecutionError<F> {
            fn from(value: $error) -> Self {
                Self::$variant(value)
            }
        }
    };
}

setup_error!(Failure, Initial);
setup_error!(InitError, Init);
setup_error!(Error, Manager);
execution_error!(Failure, Transaction);

#[cfg(feature = "std")]
mod host_errors {
    use super::*;
    setup_error!(crate::WaitInitError, Wait);
    setup_error!(crate::delegation::AsyncConfigError, Delegation);
    setup_error!(crate::delegation::WorkerError, Worker);
    execution_error!(crate::WaitError, Wait);
    execution_error!(crate::dispatch::SharedError, Dispatched);
    execution_error!(crate::delegation::AsyncError, Delegation);
}

#[doc(hidden)]
pub trait WorkerBackend: crate::spi::SegmentedBackend {}

impl WorkerBackend for __DefaultBackend {}
#[cfg(all(
    feature = "version-groups",
    feature = "version32",
    not(feature = "version64")
))]
impl WorkerBackend for crate::__UngroupedBackend {}
#[cfg(feature = "version-groups")]
impl<M: crate::spi::VersionGroups> WorkerBackend for crate::__GroupedBackend<M> {}

#[doc(hidden)]
pub fn manager<B: WorkerBackend>() -> Result<Manager<B>, SetupError> {
    Ok(Manager::new(__WORKER_POLICY)?)
}

#[doc(hidden)]
pub fn growth_policy(segments: usize) -> GrowthPolicy {
    // The compiler limits the segment count to the logical u32 capacity.
    let limit = u32::try_from(segments).unwrap_or(u32::MAX);
    GrowthPolicy {
        max_additions: limit,
        max_resubmissions: limit,
    }
}

#[cfg(feature = "std")]
#[doc(hidden)]
pub const WAIT: crate::WaitPolicy = crate::WaitPolicy::max_resubmissions(64);

#[cfg(feature = "std")]
#[doc(hidden)]
pub fn wait_result<T, F>(report: crate::WaitReport<T>) -> Result<T, ExecutionError<F>> {
    if let Some(error) = report.error {
        return Err(ExecutionError::Wait(error));
    }
    report.last.ok_or(ExecutionError::MissingReport)
}
