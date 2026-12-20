//! Bounded host-side protocol for appending one physical segment.
//!
//! Keep each outstanding right until publication or successful cancellation.
//! Dropping it never runs STM and strands the reservation. Other workers
//! cannot take over, even when the original owner stops. After poisoning or
//! version exhaustion, stop updates and quiesce all users. On supported
//! stores park outstanding rights before exclusive version maintenance.
//! Forced termination and automatic recovery are outside this protocol.

mod maintenance;
mod program;
pub(super) use maintenance::Pending;
pub use maintenance::Resumed;
#[cfg(test)]
mod tests;

use super::*;
use std::{fmt, ops::ControlFlow};
use stm::{Error, Policy, SegmentedError};
use stm_spi::{Counters, Fault};

/// The three closed management programs have fixed worst-case sizes.
pub const MANAGEMENT_READS: usize = 11;
pub const MANAGEMENT_WRITES: usize = 9;
pub const MANAGEMENT_INSTRUCTIONS: u32 = 29;

pub struct Manager<B: SegmentedBackend> {
    scratch: B::Scratch<MANAGEMENT_READS, MANAGEMENT_WRITES>,
    policy: Policy,
    #[cfg(test)]
    probe: tests::Probe,
}

impl<B: SegmentedBackend> Manager<B> {
    /// Check the longest path through all phases before allowing a reservation.
    pub fn new(policy: Policy) -> Result<Self, Error> {
        if policy.instruction_budget() < MANAGEMENT_INSTRUCTIONS {
            return Err(Error::Budget);
        }
        Ok(Self {
            scratch: B::scratch(),
            policy,
            #[cfg(test)]
            probe: tests::Probe::default(),
        })
    }

    pub fn take_counters(&mut self) -> Option<Counters> {
        B::take_counters(&mut self.scratch)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrowthError {
    NotShortage,
    ForeignStore,
    InProgress,
    Capacity,
    ByteBudget,
    EpochExhausted,
    Mismatch,
    Poisoned,
    Stm(Error),
}

#[must_use]
#[derive(Debug)]
pub struct GrowthReport<T, E = GrowthError> {
    pub result: Result<T, E>,
    pub attempts: u32,
    pub conflicts: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelCause {
    Allocation,
    Requested,
    Publication(GrowthError),
}

#[must_use]
pub struct CancelReport<'a, O> {
    pub cause: CancelCause,
    pub result: Result<(), CancelFailure<'a, O>>,
    pub attempts: u32,
    pub conflicts: u32,
}

#[must_use]
pub struct PublishFailure<'a, O: PoolOwner> {
    pub error: GrowthError,
    pub prepared: Prepared<'a, O>,
}

#[must_use]
pub struct CancelFailure<'a, O> {
    pub error: GrowthError,
    pub pending: Cancellation<'a, O>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    owner: usize,
    id: u32,
    epoch: u32,
}

pub type PrepareResult<'a, O> = Result<Prepared<'a, O>, CancelReport<'a, O>>;

/// The unique right to initialize or cancel a reservation.
///
/// ```compile_fail,E0382
/// use stm_backends::Tl2;
/// use stm_host::{Manager, PoolStore, Reservation};
/// fn duplicate(r: Reservation<'_, PoolStore<Tl2,13,2,1,1>>, cx: &mut Manager<Tl2>) {
///     let prepared = r.prepare(cx);
///     let _ = r.cancel(cx);
/// }
/// ```
#[must_use]
pub struct Reservation<'a, O> {
    db: &'a O,
    key: Key,
}

/// Holds the original allocation even after all publication attempts fail.
#[must_use]
pub struct Prepared<'a, O: PoolOwner> {
    reserved: Reservation<'a, O>,
    cells: Vec<<O::Backend as SegmentedBackend>::Cell>,
    cause: CancelCause,
}

/// No memory remains attached to this right. It permits only cancellation.
///
/// ```compile_fail,E0599
/// use stm_backends::Tl2;
/// use stm_host::{Cancellation, Manager, PoolStore};
/// fn restart(r: Cancellation<'_, PoolStore<Tl2,13,2,1,1>>, cx: &mut Manager<Tl2>) {
///     let _ = r.publish(cx);
/// }
/// ```
#[must_use]
pub struct Cancellation<'a, O> {
    reserved: Reservation<'a, O>,
    cause: CancelCause,
}

impl<O> fmt::Debug for CancelReport<'_, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelReport")
            .field("cause", &self.cause)
            .field("result", &self.result)
            .field("attempts", &self.attempts)
            .field("conflicts", &self.conflicts)
            .finish()
    }
}

impl<O> fmt::Debug for Reservation<'_, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.key.fmt(f)
    }
}

impl<O: PoolOwner> fmt::Debug for Prepared<'_, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prepared")
            .field("reservation", &self.reserved)
            .field("cause", &self.cause)
            .finish()
    }
}

impl<O: PoolOwner> fmt::Debug for PublishFailure<'_, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PublishFailure")
            .field("error", &self.error)
            .field("reservation", &self.prepared.reserved.key)
            .finish()
    }
}

impl<O> fmt::Debug for CancelFailure<'_, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelFailure")
            .field("error", &self.error)
            .field("reservation", &self.pending.reserved.key)
            .finish()
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Reserve(u32),
    Publish(Key),
    Cancel(Key),
}

enum Failure {
    Rejected(GrowthError),
    Stm(Fault),
}
impl From<Fault> for Failure {
    fn from(value: Fault) -> Self {
        Self::Stm(value)
    }
}
impl From<BeginError> for Failure {
    fn from(value: BeginError) -> Self {
        match value {
            BeginError::Poisoned => Self::Rejected(GrowthError::Poisoned),
            BeginError::Fault(fault) => Self::Stm(fault),
        }
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: u32, T>
    PoolStore<B, N, S, L, D, T>
{
    /// Consume the stopped store. Retain the committed header, including
    /// any stranded reservation, and yield only published cells in slot order.
    /// Discard a poisoned store without trusting its contents.
    pub fn into_values(self) -> Result<([u32; N], impl Iterator<Item = u32>), GrowthError> {
        let table = self
            .store
            .table
            .into_inner()
            .map_err(|_| GrowthError::Poisoned)?;
        Ok((
            B::into_values(self.store.fixed),
            table.segments.into_iter().flatten().map(B::into_value),
        ))
    }

    /// Pass the error from a completed user request. Ok(None) means that
    /// a fresh user request can be submitted without first growing.
    /// Pass the actual outcome unchanged. Do not synthesize a shortage.
    /// A stranded reservation blocks further growth until its owner resumes.
    /// No destructor executes a transaction or transfers the right.
    pub fn reserve(
        &self,
        shortage: SegmentedError,
        manager: &mut Manager<B>,
    ) -> GrowthReport<Option<Reservation<'_, Self>>> {
        let reject = |error| GrowthReport {
            result: Err(error),
            attempts: 0,
            conflicts: 0,
        };
        let SegmentedError::PoolExhausted { owner, required } = shortage else {
            return reject(GrowthError::NotShortage);
        };
        if owner != self.store.id {
            return reject(GrowthError::ForeignStore);
        }
        if required == 0 {
            return reject(GrowthError::NotShortage);
        }
        if required > S as u32 * L {
            return reject(GrowthError::Capacity);
        }
        let GrowthReport {
            result,
            attempts,
            conflicts,
        } = self.execute(Operation::Reserve(required), manager, None);
        GrowthReport {
            result: result.map(|key| key.map(|key| Reservation { db: self, key })),
            attempts,
            conflicts,
        }
    }

    fn execute(
        &self,
        op: Operation,
        manager: &mut Manager<B>,
        mut cells: Option<&mut Vec<B::Cell>>,
    ) -> GrowthReport<Option<Key>> {
        let mut state = manager.policy.start();
        loop {
            let (outcome, rejected) = match self.once(op, manager, &mut state, cells.as_deref_mut())
            {
                Ok(value) => (Ok(value), None),
                Err(Failure::Stm(fault)) => (Err(fault), None),
                // This private abort marker only drives AttemptState accounting.
                Err(Failure::Rejected(error)) => (Err(Fault::Aborted(0)), Some(error)),
            };
            match state.finish(outcome) {
                ControlFlow::Continue(next) => state = next,
                ControlFlow::Break(report) => {
                    return GrowthReport {
                        result: report
                            .result
                            .map_err(|error| rejected.unwrap_or(GrowthError::Stm(error))),
                        attempts: report.attempts,
                        conflicts: report.conflicts,
                    };
                }
            }
        }
    }
}

impl<
    'a,
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: u32,
    T: NodeCells,
> Reservation<'a, PoolStore<B, N, S, L, D, T>>
{
    /// Initialize outside STM. Allocation failure starts a separate cancel request.
    pub fn prepare(
        self,
        manager: &mut Manager<B>,
    ) -> PrepareResult<'a, PoolStore<B, N, S, L, D, T>> {
        let width = self.db.store.width;
        #[cfg(test)]
        let width = manager.probe.allocation_size(width);
        match PoolStore::<B, N, S, L, D, T>::allocate(width, self.key.id, (self.key.id + 1) * L) {
            Ok(cells) => Ok(Prepared {
                reserved: self,
                cells,
                cause: CancelCause::Requested,
            }),
            Err(_) => Err(Cancellation {
                reserved: self,
                cause: CancelCause::Allocation,
            }
            .resume(manager)),
        }
    }

    pub fn cancel(self, manager: &mut Manager<B>) -> CancelReport<'a, PoolStore<B, N, S, L, D, T>> {
        Cancellation {
            reserved: self,
            cause: CancelCause::Requested,
        }
        .resume(manager)
    }
}

impl<'a, B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: u32, T>
    Prepared<'a, PoolStore<B, N, S, L, D, T>>
{
    /// Retry only publication, returning the original allocation on failure.
    pub fn publish(
        mut self,
        manager: &mut Manager<B>,
    ) -> GrowthReport<(), PublishFailure<'a, PoolStore<B, N, S, L, D, T>>> {
        let GrowthReport {
            result,
            attempts,
            conflicts,
        } = self.reserved.db.execute(
            Operation::Publish(self.reserved.key),
            manager,
            Some(&mut self.cells),
        );
        GrowthReport {
            result: result.map(|_| ()).map_err(|error| {
                self.cause = CancelCause::Publication(error);
                PublishFailure {
                    error,
                    prepared: self,
                }
            }),
            attempts,
            conflicts,
        }
    }

    /// Discard once, outside any management attempt. Preserve the last
    /// publication error if the application is abandoning publication.
    pub fn cancel(self, manager: &mut Manager<B>) -> CancelReport<'a, PoolStore<B, N, S, L, D, T>> {
        drop(self.cells);
        Cancellation {
            reserved: self.reserved,
            cause: self.cause,
        }
        .resume(manager)
    }
}

impl<'a, B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: u32, T>
    Cancellation<'a, PoolStore<B, N, S, L, D, T>>
{
    pub fn resume(self, manager: &mut Manager<B>) -> CancelReport<'a, PoolStore<B, N, S, L, D, T>> {
        let GrowthReport {
            result,
            attempts,
            conflicts,
        } = self
            .reserved
            .db
            .execute(Operation::Cancel(self.reserved.key), manager, None);
        CancelReport {
            cause: self.cause,
            result: result.map(|_| ()).map_err(|error| CancelFailure {
                error,
                pending: self,
            }),
            attempts,
            conflicts,
        }
    }
}
