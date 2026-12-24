//! Bounded host-side protocols for adding or retiring a physical segment.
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
pub use program::trim::{Spare, TrimManager, TrimOutcome};
#[cfg(test)]
mod tests;

use super::*;
use core::{fmt, ops::ControlFlow};
use stm::{Error, NoWait, Notify, Policy, SegmentedError};
use stm_spi::{Counters, Fault};

/// Carried by value in management views and rights. Ordinary owners use
/// NoWait so they need no pointer to a registry.
#[doc(hidden)]
pub trait Change: Copy {
    fn management_closed(self) -> bool;
    fn notify_change(self);
}

impl Change for NoWait {
    fn management_closed(self) -> bool {
        false
    }
    fn notify_change(self) {}
}

impl<H: Notify> Change for &H {
    fn management_closed(self) -> bool {
        self.is_closed()
    }
    fn notify_change(self) {
        self.notify()
    }
}

/// Worst-case sizes for the original FreeList programs.
pub const MANAGEMENT_READS: usize = 12;
pub const MANAGEMENT_WRITES: usize = 10;
pub const MANAGEMENT_INSTRUCTIONS: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManagementBounds {
    pub reads: usize,
    pub writes: usize,
    pub instructions: u32,
}

impl ManagementBounds {
    const fn growth(kind: Kind, l: u32, levels: u32) -> Option<Self> {
        let l = l as u64;
        let mut h = 0;
        let z = match kind {
            Kind::FreeList => {
                return Some(Self {
                    reads: MANAGEMENT_READS,
                    writes: MANAGEMENT_WRITES,
                    instructions: MANAGEMENT_INSTRUCTIONS,
                });
            }
            Kind::WorkerFreeList(j) => {
                if (j as u64) < l {
                    j as u64
                } else {
                    l
                }
            }
            Kind::Indexed => l,
            Kind::Bitmap | Kind::HierarchicalBitmap => {
                let mut words = 0;
                while h < levels {
                    // The new range can overlap one partial word at each level.
                    words += l.div_ceil(32u64 << (5 * h)) + 1;
                    h += 1;
                }
                words
            }
        };
        let instructions = MANAGEMENT_INSTRUCTIONS as u64 + 8 * z + 4 * (h as u64 + 1);
        let reads = MANAGEMENT_READS as u64 + z;
        let writes = MANAGEMENT_WRITES as u64 + 2 * z;
        if instructions > u32::MAX as u64 || reads > usize::MAX as u64 || writes > usize::MAX as u64
        {
            return None;
        }
        Some(Self {
            reads: reads as usize,
            writes: writes as usize,
            instructions: instructions as u32,
        })
    }
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> PoolStore<B, N, S, L, T, M>
{
    /// Conservative per-attempt limits for all phases, including publication.
    pub const fn growth_bounds() -> Option<ManagementBounds> {
        let Some(layout) = Self::layout() else {
            return None;
        };
        ManagementBounds::growth(M::POLICY, L, layout.levels())
    }
}

pub type Manager<B> = SizedManager<B, MANAGEMENT_READS, MANAGEMENT_WRITES>;

pub struct SizedManager<B: SegmentedBackend, const R: usize, const W: usize> {
    scratch: B::Scratch<R, W>,
    policy: Policy,
    #[cfg(test)]
    probe: tests::Probe,
}

impl<B: SegmentedBackend, const R: usize, const W: usize> SizedManager<B, R, W> {
    /// Preserve the FreeList minimum. The owner checks its own shape at submission.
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

    fn check(&self, need: ManagementBounds) -> Result<(), GrowthError> {
        Self::check_policy(self.policy, need)
    }

    fn check_policy(policy: Policy, need: ManagementBounds) -> Result<(), GrowthError> {
        // The constructor already checked the base instruction budget.
        if R < need.reads {
            Err(GrowthError::Stm(Error::ReadFull))
        } else if W < need.writes {
            Err(GrowthError::Stm(Error::WriteFull))
        } else if need.instructions > MANAGEMENT_INSTRUCTIONS
            && policy.instruction_budget() < need.instructions
        {
            Err(GrowthError::Stm(Error::Budget))
        } else {
            Ok(())
        }
    }

    pub fn take_counters(&mut self) -> Option<Counters> {
        B::take_counters(&mut self.scratch)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrowthError {
    Allocation,
    NotShortage,
    AdditionLimit,
    ForeignStore,
    /// Another management operation is active or the store has closed
    /// admission for maintenance.
    InProgress,
    Capacity,
    ByteBudget,
    EpochExhausted,
    TableGenerationExhausted,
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
    Initialization(GrowthError),
    Allocation,
    Requested,
    Publication(GrowthError),
}

#[must_use]
pub struct CancelReport<'a, O, J = NoWait> {
    pub cause: CancelCause,
    pub result: Result<(), CancelFailure<'a, O, J>>,
    pub attempts: u32,
    pub conflicts: u32,
}

#[must_use]
pub struct PublishFailure<'a, O: PoolOwner, J = NoWait> {
    pub error: GrowthError,
    pub prepared: Prepared<'a, O, J>,
}

#[must_use]
pub struct CancelFailure<'a, O, J = NoWait> {
    pub error: GrowthError,
    pub pending: Cancellation<'a, O, J>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    owner: usize,
    id: u32,
    epoch: u32,
}

pub type PrepareResult<'a, O, J = NoWait> = Result<Prepared<'a, O, J>, CancelReport<'a, O, J>>;

/// The unique right to initialize or cancel a reservation.
///
/// ```compile_fail,E0382
/// use stm_backends::Tl2;
/// use stm_alloc::{Manager, spi::PoolStore, Reservation};
/// fn duplicate(r: Reservation<'_, PoolStore<Tl2,14,2,1>>, cx: &mut Manager<Tl2>) {
///     let prepared = r.prepare(cx);
///     let _ = r.cancel(cx);
/// }
/// ```
#[must_use]
pub struct Reservation<'a, O, J = NoWait> {
    db: &'a O,
    change: J,
    key: Key,
}

/// Holds the original allocation even after all publication attempts fail.
#[must_use]
pub struct Prepared<'a, O: PoolOwner, J = NoWait> {
    reserved: Reservation<'a, O, J>,
    cells: Vec<<O::Backend as SegmentedBackend>::Cell>,
    fresh: Option<Vec<u32>>,
    cause: CancelCause,
}

/// No memory remains attached to this right. It permits only cancellation.
///
/// ```compile_fail,E0599
/// use stm_backends::Tl2;
/// use stm_alloc::{Cancellation, Manager, spi::PoolStore};
/// fn restart(r: Cancellation<'_, PoolStore<Tl2,14,2,1>>, cx: &mut Manager<Tl2>) {
///     let _ = r.publish(cx);
/// }
/// ```
#[must_use]
pub struct Cancellation<'a, O, J = NoWait> {
    reserved: Reservation<'a, O, J>,
    cause: CancelCause,
}

impl<O, J> fmt::Debug for CancelReport<'_, O, J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelReport")
            .field("cause", &self.cause)
            .field("result", &self.result)
            .field("attempts", &self.attempts)
            .field("conflicts", &self.conflicts)
            .finish()
    }
}

impl<O, J> fmt::Debug for Reservation<'_, O, J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.key.fmt(f)
    }
}

impl<O: PoolOwner, J> fmt::Debug for Prepared<'_, O, J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prepared")
            .field("reservation", &self.reserved)
            .field("cause", &self.cause)
            .finish()
    }
}

impl<O: PoolOwner, J> fmt::Debug for PublishFailure<'_, O, J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PublishFailure")
            .field("error", &self.error)
            .field("reservation", &self.prepared.reserved.key)
            .finish()
    }
}

impl<O, J> fmt::Debug for CancelFailure<'_, O, J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelFailure")
            .field("error", &self.error)
            .field("reservation", &self.pending.reserved.key)
            .finish()
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Reserve { required: u32, allow_addition: bool },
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

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy>
    PoolStore<B, N, S, L, T, M>
{
    /// Consume the stopped store. Retain the committed header, including
    /// any stranded reservation, and yield only published cells in slot order.
    /// Discard a poisoned store without trusting its contents.
    pub fn into_values(self) -> Result<([u32; N], impl Iterator<Item = u32>), GrowthError> {
        let table = self.store.table;
        if table.issued.is_poisoned() {
            return Err(GrowthError::Poisoned);
        }
        let published = table.current().published();
        Ok((
            B::into_values(self.store.fixed),
            table
                .segments
                .into_iter()
                .take(published)
                .flat_map(|d| d.cells.into_inner().expect("published segment"))
                .map(B::into_value),
        ))
    }

    /// Pass the error from a completed user request. Ok(None) means that
    /// a fresh user request can be submitted without first growing.
    /// Pass the actual outcome unchanged. Do not synthesize a shortage.
    /// A stranded reservation blocks further growth until its owner resumes.
    /// No destructor executes a transaction or transfers the right.
    pub fn reserve<const R: usize, const W: usize>(
        &self,
        shortage: SegmentedError,
        manager: &mut SizedManager<B, R, W>,
    ) -> GrowthReport<Option<Reservation<'_, Self>>> {
        self.reserve_if(shortage, manager, true, NoWait)
    }

    pub(crate) fn reserve_if<const R: usize, const W: usize, J: Change>(
        &self,
        shortage: SegmentedError,
        manager: &mut SizedManager<B, R, W>,
        allow_addition: bool,
        change: J,
    ) -> GrowthReport<Option<Reservation<'_, Self, J>>> {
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
        } = self.execute(
            Operation::Reserve {
                required,
                allow_addition,
            },
            manager,
            None,
            change,
        );
        GrowthReport {
            result: result.map(|key| {
                key.map(|key| Reservation {
                    db: self,
                    key,
                    change,
                })
            }),
            attempts,
            conflicts,
        }
    }

    fn execute<const R: usize, const W: usize, J: Change>(
        &self,
        op: Operation,
        manager: &mut SizedManager<B, R, W>,
        mut prepared: Option<&mut Prepared<'_, Self, J>>,
        change: J,
    ) -> GrowthReport<Option<Key>> {
        if change.management_closed() {
            return GrowthReport {
                result: Err(GrowthError::InProgress),
                attempts: 0,
                conflicts: 0,
            };
        }
        // A new manager may have been supplied after preparation or parking.
        // Never stage cells or start an attempt with insufficient capacity.
        let need = match op {
            Operation::Cancel(_) => Some(ManagementBounds {
                reads: 5,
                writes: 3,
                instructions: 15,
            }),
            _ => ManagementBounds::growth(M::POLICY, L, Self::scalar_layout().levels()),
        };
        if let Err(error) = need
            .ok_or(GrowthError::Mismatch)
            .and_then(|need| manager.check(need))
        {
            return GrowthReport {
                result: Err(error),
                attempts: 0,
                conflicts: 0,
            };
        }
        let report = management_request(manager.policy, |state| {
            self.once(op, manager, state, prepared.as_deref_mut())
        });
        // The table now matches the committed header. The attempt, issued
        // lock and any staging borrows have all been released by once().
        if matches!(
            (op, report.result),
            (Operation::Reserve { .. }, Ok(Some(_)))
                | (Operation::Publish(_) | Operation::Cancel(_), Ok(_))
        ) {
            change.notify_change();
        }
        report
    }
}

fn management_request<T>(
    policy: Policy,
    mut once: impl FnMut(&mut stm::AttemptState) -> Result<T, Failure>,
) -> GrowthReport<T> {
    let mut state = policy.start();
    loop {
        let (outcome, rejected) = match once(&mut state) {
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

impl<
    'a,
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
    J: Change,
> Reservation<'a, PoolStore<B, N, S, L, T, M>, J>
{
    /// Initialize outside STM. Allocation failure starts a separate cancel request.
    pub fn prepare<const R: usize, const W: usize>(
        self,
        manager: &mut SizedManager<B, R, W>,
    ) -> PrepareResult<'a, PoolStore<B, N, S, L, T, M>, J> {
        let allocated = (|| {
            if self.change.management_closed() {
                return Err(GrowthError::InProgress);
            }
            let width = self.db.store.width;
            #[cfg(test)]
            let width = manager.probe.allocation_size(width);
            let id = self.key.id;
            let high = self.db.high_water.load(SeqCst);
            if high > S || id as usize > high {
                return Err(GrowthError::Mismatch);
            }
            let restore = ((id as usize) < high).then_some(self.db);
            let cells = PoolStore::<B, N, S, L, T, M>::allocate(width, id, None, restore)?;
            let fresh = if restore.is_none() {
                let len = L as usize;
                #[cfg(test)]
                let len = manager.probe.history_size(len);
                Some(zeroes(len)?)
            } else {
                None
            };
            Ok((cells, fresh))
        })();
        // All partially initialized buffers are dropped before cancellation.
        match allocated {
            Ok((cells, fresh)) => Ok(Prepared {
                reserved: self,
                cells,
                fresh,
                cause: CancelCause::Requested,
            }),
            Err(error) => Err(Cancellation {
                reserved: self,
                cause: match error {
                    GrowthError::Allocation => CancelCause::Allocation,
                    other => CancelCause::Initialization(other),
                },
            }
            .resume(manager)),
        }
    }

    pub fn cancel<const R: usize, const W: usize>(
        self,
        manager: &mut SizedManager<B, R, W>,
    ) -> CancelReport<'a, PoolStore<B, N, S, L, T, M>, J> {
        Cancellation {
            reserved: self,
            cause: CancelCause::Requested,
        }
        .resume(manager)
    }
}

impl<
    'a,
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T,
    M: SegmentedPolicy,
    J: Change,
> Prepared<'a, PoolStore<B, N, S, L, T, M>, J>
{
    /// Retry only publication, returning the original allocation on failure.
    pub fn publish<const R: usize, const W: usize>(
        mut self,
        manager: &mut SizedManager<B, R, W>,
    ) -> GrowthReport<(), PublishFailure<'a, PoolStore<B, N, S, L, T, M>, J>> {
        let change = self.reserved.change;
        let GrowthReport {
            result,
            attempts,
            conflicts,
        } = self.reserved.db.execute(
            Operation::Publish(self.reserved.key),
            manager,
            Some(&mut self),
            change,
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
    pub fn cancel<const R: usize, const W: usize>(
        self,
        manager: &mut SizedManager<B, R, W>,
    ) -> CancelReport<'a, PoolStore<B, N, S, L, T, M>, J> {
        drop(self.cells);
        drop(self.fresh);
        Cancellation {
            reserved: self.reserved,
            cause: self.cause,
        }
        .resume(manager)
    }
}

impl<
    'a,
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T,
    M: SegmentedPolicy,
    J: Change,
> Cancellation<'a, PoolStore<B, N, S, L, T, M>, J>
{
    pub fn resume<const R: usize, const W: usize>(
        self,
        manager: &mut SizedManager<B, R, W>,
    ) -> CancelReport<'a, PoolStore<B, N, S, L, T, M>, J> {
        let GrowthReport {
            result,
            attempts,
            conflicts,
        } = self.reserved.db.execute(
            Operation::Cancel(self.reserved.key),
            manager,
            None,
            self.reserved.change,
        );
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
