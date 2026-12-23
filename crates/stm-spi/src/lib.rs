//! Backend traits, transaction faults, and shared log types.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(not(target_has_atomic = "32"))]
compile_error!("EffectSTM requires 32-bit atomic operations");

mod log;
mod segmented;
pub use log::{Entry, Log, Read, SharedRead};
pub use segmented::{BeginError, SegmentGuard, SegmentedBackend, SegmentedRebase, SegmentedStore};

/// The stage at which an attempt encountered contention.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictReason {
    Begin,
    Read,
    WriteLock,
    ClockReservation,
    Validation,
}

/// A failure of one attempt, including failures in the transaction body.
/// Only `Conflict` allows another attempt with the same input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    Conflict(ConflictReason),
    /// An explicit abort with an application-defined code.
    Aborted(u32),
    /// A retry request or failed condition returned to the caller.
    WouldBlock,
    ReadFull,
    WriteFull,
    Arithmetic,
    Budget,
    /// A new version cannot be issued without wrapping.
    VersionExhausted,
    /// No fresh writer ID remains for this scratch. Rebase cannot restore IDs.
    WriterIdExhausted,
    /// A malformed, stale or disallowed null pool reference.
    InvalidRef,
    /// The selected free node has no unused generation.
    GenerationExhausted,
    /// The requested slot is outside the store.
    OutOfBounds,
}

/// Per-worker diagnostics. Each `None` denotes a missing measurement.
/// A measured count of zero is `Some(0)`. The default has no measurements.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Counters {
    /// Compare-and-swap operations, including unsuccessful ones.
    pub cas_attempts: Option<u64>,
    /// Validation passes, including those stopped by a conflict.
    pub validations: Option<u64>,
    /// Individual entries examined during scans.
    pub scanned_entries: Option<u64>,
}

/// A trusted implementation of the STM protocol.
///
/// Shared values use `AtomicU32`. All atomic accesses to values and metadata
/// use sequential consistency. Implementations must bound retries internally
/// and keep observations consistent even for attempts that later abort.
///
/// Ending an attempt releases both borrows, allowing the worker to reuse its
/// scratch space and the caller to recover the store.
///
/// ```
/// use stm_spi::{Attempt, Backend, Fault};
///
/// fn run<B: Backend>() -> Result<[u32; 1], Fault> {
///     let store = B::init([0]);
///     let mut scratch = B::scratch::<1, 1>();
///     B::begin(&store, &mut scratch)?.abort();
///     B::begin(&store, &mut scratch)?.commit()?;
///     Ok(B::into_values(store))
/// }
/// ```
pub trait Backend: Sized + Send + Sync + 'static {
    /// Unique identifier for backend selection and measurement.
    const ID: &'static str;
    /// Request optional read hints from generated fixed-store transactions.
    /// The protocol must also work when the caller supplies no hints.
    const PREFETCH_READS: bool = false;
    /// Opt into retry preparation for eligible fixed-store transactions.
    const PREPARE_RETRY: bool = false;
    /// Also record attempts and delay retries for fixed-store transactions
    /// with a static write bound above one, a longest path of at most 256
    /// instructions and a budget covering that path. These transactions
    /// never receive an [`Attempt::prepare_retry`] hint.
    const MULTI_WRITE_BACKOFF: bool = false;
    /// The store must have nonzero size even for zero cells so that references
    /// to distinct live stores have distinct addresses.
    type Store<const N: usize>: Send + Sync + 'static;
    /// Reusable worker state with capacities for R distinct shared reads and
    /// W distinct writes. Neither capacity has a positive minimum.
    type Scratch<const R: usize, const W: usize>: Send + 'static;
    /// Borrows the store and exclusively borrows the worker's scratch space.
    ///
    /// ```compile_fail,E0499
    /// use stm_spi::{Attempt, Backend, Fault};
    /// fn overlap<B: Backend>(s: &B::Store<1>, cx: &mut B::Scratch<1, 1>) -> Result<(), Fault> {
    ///     let tx = B::begin(s, cx)?;
    ///     B::begin(s, cx)?.abort();
    ///     tx.commit()
    /// }
    /// ```
    ///
    /// ```compile_fail,E0505
    /// use stm_spi::{Attempt, Backend, Fault};
    /// fn recover<B: Backend>(s: B::Store<1>, cx: &mut B::Scratch<1, 1>) -> Result<(), Fault> {
    ///     let tx = B::begin(&s, cx)?;
    ///     let _ = B::into_values(s);
    ///     tx.commit()
    /// }
    /// ```
    type Tx<'a, const N: usize, const R: usize, const W: usize>: Attempt
    where
        Self: 'a;

    /// Creates the shared store from the given slot values.
    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N>;

    /// Consumes the store and returns its committed values in slot order.
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N];

    /// Creates idle worker state with supported counters initialized to zero.
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W>;

    /// Select a deterministic retry delay sequence for this worker without
    /// changing its contention history. Backends without sequences ignore it.
    fn seed_backoff<const R: usize, const W: usize>(
        _scratch: &mut Self::Scratch<R, W>,
        _seed: u32,
    ) {
    }

    /// Optional physical slot that caused the last attempt to conflict.
    /// Inspect only after cleanup of a conflicting attempt on this scratch,
    /// before the next begin. A backend providing hints must invalidate the
    /// previous hint on begin. A hint may guide scheduling, never validation.
    fn last_conflict_slot<const R: usize, const W: usize>(
        _scratch: &Self::Scratch<R, W>,
    ) -> Option<usize> {
        None
    }

    /// Returns accumulated measurements and resets supported counters to zero.
    /// Include failed starts, aborts, successful commits and failed commits.
    /// Starting a new attempt must preserve the totals since the last reset.
    /// Return `None` when diagnostics are unavailable. For partial coverage
    /// leave each unsupported field of [`Counters`] as `None`.
    fn take_counters<const R: usize, const W: usize>(
        _scratch: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        None
    }

    /// Optional bounded delay after cleanup and before the next `begin`.
    /// Generated callers use the transactions eligible for
    /// [`Attempt::prepare_retry`], independently of [`Self::PREPARE_RETRY`],
    /// plus those enabled by [`Self::MULTI_WRITE_BACKOFF`].
    /// They pass the latest reason and total conflicts in this request.
    /// Keep the delay bounded even for arbitrary counts.
    fn retry_backoff(_reason: ConflictReason, _conflicts: u32) {}

    /// Record a completed attempt for the same transactions as
    /// [`Self::retry_backoff`]. Called after cleanup, including on success
    /// and the last conflict. Keep updates bounded and local to this worker.
    /// History may guide delays only. It cannot affect correctness.
    fn record_attempt<const R: usize, const W: usize>(
        _scratch: &mut Self::Scratch<R, W>,
        _outcome: Result<(), Fault>,
    ) {
    }

    /// Delay only when a retry follows [`Self::record_attempt`]. The default
    /// preserves the stateless backoff for existing implementations.
    fn retry_backoff_with_scratch<const R: usize, const W: usize>(
        _scratch: &Self::Scratch<R, W>,
        reason: ConflictReason,
        conflicts: u32,
    ) {
        Self::retry_backoff(reason, conflicts);
    }

    /// Starts one attempt with empty logs. Even a failed start counts as an
    /// attempt. On failure, release all acquired resources before returning,
    /// leaving shared values unchanged and scratch immediately reusable.
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault>;
}

/// A failed precondition for exclusive maintenance. Stop using the store
/// and investigate the remaining resource before resuming operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RebaseError {
    /// A lock is still held after all attempts should have ended.
    Locked,
    /// A reader registration, participant or priority announcement remains.
    Registered,
    /// An owner's table or pending reservation lock was poisoned.
    Poisoned,
    /// The published layout, budget, reservation or prepared segment disagrees.
    Mismatch,
    /// An owner tried to retrieve a parked right before maintenance succeeded.
    NotRebased,
}

/// Optional, explicit version maintenance for a complete fixed-size store.
///
/// Stop admitting requests and finish all attempts (including readers and
/// retries) before taking exclusive ownership. Never use this operation on
/// just the fixed part of a segmented store. Re-share the store and obtain
/// fresh handles after success. A request that exhausted the version space
/// has ended and any resubmission counts as a new request.
pub trait Rebase: Backend {
    /// Check every precondition before modifying anything. On error leave
    /// even the metadata unchanged. On success reset only version metadata
    /// in place, preserving committed values, layout and worker diagnostics.
    /// Once changes start, perform only bounded, infallible SeqCst stores
    /// without callbacks or allocation. Never invoke this from an attempt.
    fn rebase<const N: usize>(store: &mut Self::Store<N>) -> Result<(), RebaseError>;
}

/// A single live attempt. Implementations must prevent duplication of the
/// guard. The caller commits only after a successful body and aborts on any
/// body failure, including read and write errors.
///
/// Both operations release acquired resources exactly once and leave scratch
/// reusable. Dropping an unfinished guard must have the same cleanup effect
/// as aborting. Normal failures must be handled explicitly because destructors
/// need not run when a panic terminates the process.
///
/// ```compile_fail,E0382
/// use stm_spi::Attempt;
/// fn reuse<T: Attempt>(tx: T) {
///     let _ = tx.commit();
///     tx.abort();
/// }
/// ```
///
/// ```compile_fail,E0382
/// use stm_spi::Attempt;
/// fn reuse<T: Attempt>(tx: T) {
///     tx.abort();
///     let _ = tx.commit();
/// }
/// ```
pub trait Attempt: Sized {
    /// Optional contention management before the first operation on a retry.
    /// The slot is a possible write target, never a promise to write.
    /// Generated callers report prior conflicts in this request, starting
    /// at one. Backends must bound any waiting even for arbitrary counts.
    /// The hint must not consume log capacity or expose a value. A conflict
    /// ends this attempt through the usual abort path. Any acquired resources
    /// must also be released on a read-only commit, abort or drop.
    fn prepare_retry(&mut self, _slot: usize, _conflicts: u32) -> Result<(), Fault> {
        Ok(())
    }

    /// Hint at upcoming slots in program order. This may inspect metadata
    /// but must never charge capacity, expose a value or report a fault.
    /// Hints may be incomplete, duplicated, invalid, or never used. A caller
    /// can supply them at any time, including after a previous observation.
    fn prefetch_reads(&mut self, _slots: &[usize]) {}

    /// Reads the latest pending write first, without using read capacity.
    /// Shared reads count distinct slots and must remain mutually consistent.
    /// Return [`Fault::ReadFull`] for a new shared read beyond capacity and
    /// [`Fault::OutOfBounds`] for any slot outside the store without panicking.
    fn read(&mut self, slot: usize) -> Result<u32, Fault>;

    /// Buffers a write, replacing any earlier write to this slot while
    /// retaining the obligation to validate any earlier shared read.
    /// Return [`Fault::WriteFull`] for a new slot beyond capacity and
    /// [`Fault::OutOfBounds`] for any slot outside the store without panicking.
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault>;

    /// Publishes all writes atomically or discards them all on failure.
    /// Complete all fallible checks before writing the first shared value.
    /// Only bounded, infallible stores and releases may follow that point.
    /// A read-only success consumes no update version.
    fn commit(self) -> Result<(), Fault>;

    /// Discards all pending writes without changing shared values.
    fn abort(self);
}
