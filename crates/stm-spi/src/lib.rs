//! Service provider interface (SPI) for backend implementers, generated code,
//! the reference interpreter and conformance tests.
//!
//! Application authors use `effect_stm::stm_module!` and call a generated
//! worker method or `bind(...).run(...)`. The macro checks effects and derives
//! the instruction bound from the transaction intermediate representation (TIR).
//! Calling [`Backend::begin`] and [`Attempt`] methods directly is public, but
//! handwritten Rust bodies receive neither of those DSL checks.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(not(target_has_atomic = "32"))]
compile_error!("EffectSTM requires 32-bit atomic operations");

mod attempt_log;
mod growing;
mod log;
mod segmented;
mod wait;
pub use attempt_log::{AttemptAccess, AttemptLog, BranchWrites};
pub use growing::{
    GrowingBackend, LogFamily, LogGrowth, LogGrowthError, LogSide, LogStorage, LogUsage,
};
pub use log::{Entry, Log, Read, SharedRead};
pub use segmented::{BeginError, SegmentGuard, SegmentedBackend, SegmentedRebase, SegmentedStore};
pub use wait::*;

/// Port-defined, CPU-local execution control for a backend's critical section.
///
/// A real guard must be non-cloneable, neither Send nor Sync, and restore
/// the saved state exactly once on drop, including under nested or overlapping
/// entries. The port must prevent CPU migration, order protected accesses
/// across both boundaries, and establish privileges before using the backend.
/// Entry and restoration must be bounded, infallible, and free of allocation,
/// waiting, callbacks, I/O and panics. This does not replace STM atomics.
///
/// Forgetting a live attempt, aborting the process or destroying its execution
/// context can prevent restoration.
pub trait LocalControl: Send + Sync + 'static {
    type Guard;
    fn enter() -> Self::Guard;
}

/// Leave local interrupts and scheduling unchanged.
pub struct NoControl;

impl LocalControl for NoControl {
    type Guard = ();
    #[inline]
    fn enter() {}
}

/// In row `r`, each column `(base, stride)` names slot `base + r * stride`.
#[doc(hidden)]
pub struct VersionFamily {
    pub rows: usize,
    pub columns: &'static [(usize, usize)],
}

/// A sparse description of the immutable version mapping for one store.
/// Apply fixed (slot, head) pairs first, including explicit self mappings.
/// In each family row, assign the remaining slots to the first unassigned
/// slot in column order. The first valid assignment wins. Ignore invalid
/// entries and leave unassigned slots mapped to themselves. Heads name
/// physical version slots directly and are never remapped recursively.
/// For N fixed slots, visit at most the first N rows of each family.
/// When N exceeds `u32::MAX`, use the identity mapping for the fixed prefix.
#[doc(hidden)]
pub trait VersionGroups: Send + Sync + 'static {
    const FIXED: &'static [(usize, usize)] = &[];
    const FAMILIES: &'static [VersionFamily] = &[];

    /// Repeated physical node layout after the fixed prefix. Empty means
    /// one version per slot. Otherwise the length is the entire node stride,
    /// including management words. At offset i within a node, use the given
    /// offset directly if it is at most i, or i itself for an invalid entry.
    /// Generated maps keep state, owner and free-list words independent.
    const NODE_HEADS: &'static [usize] = &[];
}

/// Populate the initially unassigned (u32::MAX) head field of each cell.
#[doc(hidden)]
pub fn assign_version_heads<M: VersionGroups, T>(cells: &mut [T], get: fn(&mut T) -> &mut u32) {
    const UNASSIGNED: u32 = u32::MAX;
    let n = cells.len();
    // Reserve the sentinel even for explicit self assignments. If the
    // indices cannot fit, the fixed prefix keeps the identity mapping.
    if n > u32::MAX as usize {
        return;
    }
    for &(slot, head) in M::FIXED {
        if head < n
            && let Some(cell) = cells.get_mut(slot).map(get)
            && *cell == UNASSIGNED
        {
            *cell = head as u32;
        }
    }
    for family in M::FAMILIES {
        for row in 0..family.rows.min(n) {
            let mut head = UNASSIGNED;
            for &(base, stride) in family.columns {
                let Some(slot) = row.checked_mul(stride).and_then(|i| base.checked_add(i)) else {
                    continue;
                };
                if let Some(cell) = cells.get_mut(slot).map(get)
                    && *cell == UNASSIGNED
                {
                    if head == UNASSIGNED {
                        head = slot as u32;
                    }
                    *cell = head;
                }
            }
        }
    }
}

/// Fill a fixed-store inspection buffer with the physical version index
/// for each logical slot. Return false without changes if indices cannot
/// be represented. In that case the backend uses the identity mapping.
pub fn version_heads<M: VersionGroups>(heads: &mut [u32]) -> bool {
    if heads.len() > u32::MAX as usize {
        return false;
    }
    heads.fill(u32::MAX);
    assign_version_heads::<M, _>(heads, |head| head);
    for (i, head) in heads.iter_mut().enumerate() {
        if *head == u32::MAX {
            *head = i as u32;
        }
    }
    true
}

/// The stage at which an attempt encountered contention.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictReason {
    Begin,
    Read,
    WriteLock,
    ClockReservation,
    Validation,
}

/// Outcome of a completed attempt for local contention management.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttemptOutcome {
    Committed,
    Conflict(ConflictReason),
    Aborted,
}

/// Why a transaction body stopped without returning a value. Only an
/// explicit retry or a failed check requests a condition wait. In particular,
/// a fixed pool can fail with `Failure(Fault::WouldBlock)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyExit<E> {
    Retry,
    Failure(E),
}

impl<E> From<E> for BodyExit<E> {
    fn from(error: E) -> Self {
        Self::Failure(error)
    }
}

impl<E> BodyExit<E> {
    /// Map condition waits to the caller's non-waiting error representation.
    #[inline]
    pub fn into_error(self, retry: E) -> E {
        match self {
            Self::Retry => retry,
            Self::Failure(error) => error,
        }
    }
}

/// A failure of one attempt, including failures in the transaction body.
/// Only `Conflict` allows another attempt with the same input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    Conflict(ConflictReason),
    /// An explicit abort with an application-defined code.
    Aborted(u32),
    /// A retry request, failed condition or exhausted fixed pool.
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

/// Saturating per-worker observations of selected code paths. Includes
/// aborted attempts. Snapshot before taking the ordinary counters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SpecializationDetails {
    pub attempts: u64,
    /// Conflicts by `ConflictReason` in generated fixed-store container
    /// reports, including the last attempt of an exhausted request.
    #[cfg(feature = "conflict-diagnostic")]
    pub conflicts: [u64; 5],
    /// TL2 clock CAS attempts (including lost races), also in the total CAS count.
    #[cfg(feature = "clock-cas")]
    pub clock_cas_attempts: u64,
    /// Attempts that collected at least one version in the prefix pass.
    pub prefetches: u64,
    pub prefetched_words: u64,
    /// TL2 read-only starts or SS-STM read-only commits.
    pub read_only: u64,
    /// Successful TL2 reads that needed no log entry.
    pub unlogged_reads: u64,
    /// Single-word operations requested, including fallbacks and failures.
    pub single_read_hints: u64,
    pub single_write_hints: u64,
    /// Fast-path reads and writes, excluding ordinary fallbacks.
    pub single_reads: u64,
    pub single_writes: u64,
    /// TL2 direct saved-version checks for a single matching pair.
    pub self_validations: u64,
    /// Individual previously observed versions checked during validation.
    pub rechecked_versions: u64,
    /// Distinct logical read entries actually appended to the log.
    pub read_registrations: u64,
}

/// A call includes empty logs and negative filter results. Entries count
/// inspected log items, including failed comparisons and checked hints.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScanCount {
    pub calls: u64,
    pub entries: u64,
}

/// Optional breakdown of log scans, accumulated over the same attempts as
/// [`Counters`]. Slot calls count hits plus first visits. A first
/// visit includes a lookup that fails a later capacity or version check.
/// Collisions are first visits with a positive mask.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScanDetails {
    /// Shared reads looking for an existing logical slot.
    pub slot: ScanCount,
    /// Reads and writes probing the tentative writes.
    pub pending: ScanCount,
    /// Matching write destinations to retained observations.
    pub link: ScanCount,
    /// Validation while extending the snapshot.
    pub revalidate: ScanCount,
    /// Validation after acquiring the write locks.
    pub finalize: ScanCount,
    pub slot_hits: u64,
    pub slot_first: u64,
    pub slot_collisions: u64,
    /// Exact cell matches at caller-supplied positions in the active read log.
    pub position_hits: u64,
    /// Cell rereads using a retained version without a prefetch or full pass.
    pub rereads: u64,
    /// Successful shared reads checked against a matching prefetched version.
    pub prefetched: u64,
}

impl ScanDetails {
    /// Compare with the independent total from [`Backend::take_counters`].
    pub fn scanned_entries(&self) -> u64 {
        self.slot
            .entries
            .saturating_add(self.pending.entries)
            .saturating_add(self.link.entries)
            .saturating_add(self.revalidate.entries)
            .saturating_add(self.finalize.entries)
    }
}

/// Backend implementers use this trait to supply a trusted STM protocol.
///
/// Applications should use `effect_stm::stm_module!` and its generated worker
/// or `bind(...).run(...)`. Handwritten bodies using [`Backend::begin`] directly
/// bypass DSL effect checking and TIR instruction budgeting.
///
/// Shared values use `AtomicU32`. All atomic accesses to values and metadata
/// use sequential consistency. Implementations must bound retries internally
/// and keep observations consistent even for attempts that later abort.
///
/// Ending an attempt releases both borrows, allowing the worker to reuse its
/// scratch space and the caller to recover the store.
///
/// Backend example exercising scratch reuse after abort and commit.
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
    /// Request optional direct-read hints on fixed stores.
    const PREFETCH_READS: bool = false;
    /// Allow the generated shared executor to select read-only operations.
    const READ_ONLY_HINT: bool = true;
    /// Allow the generated shared executor to use single-word operations.
    const SINGLE_WORD_HINT: bool = true;
    /// Request completion and retry hooks for short fixed-store updates.
    const RETRY_BACKOFF: bool = false;
    /// The store must have nonzero size even for zero cells so that references
    /// to distinct live stores have distinct addresses.
    type Store<const N: usize>: Send + Sync + 'static;
    /// Reusable worker state with capacities for R distinct shared reads and
    /// W distinct writes. Neither capacity has a positive minimum. For a
    /// [`GrowingBackend`] these are initial guarantees. Query
    /// [`GrowingBackend::log_capacity`] for the current capacities.
    type Scratch<const R: usize, const W: usize>: Send + 'static;
    /// Borrows the store and exclusively borrows the worker's scratch space.
    /// These backend examples demonstrate invalid overlapping borrows and
    /// premature store recovery.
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

    /// Optional physical cell responsible for the latest conflict. Read
    /// after cleanup, before the next begin, which must invalidate the hint.
    /// A scheduling hint must never substitute for validation.
    fn last_conflict_slot<const R: usize, const W: usize>(
        _scratch: &Self::Scratch<R, W>,
    ) -> Option<usize> {
        None
    }

    /// Update worker-local history after cleanup, including the last attempt.
    /// Generated callers select fixed-store updates with a fully budgeted
    /// path of at most 256 instructions and either a multi-write bound or
    /// one direct destination among the first 16 direct prefix reads.
    fn record_attempt<const R: usize, const W: usize>(
        _scratch: &mut Self::Scratch<R, W>,
        _outcome: AttemptOutcome,
    ) {
    }

    /// Diagnostic hook after a complete fixed-store container request.
    /// The retry policy and history have already been updated.
    #[doc(hidden)]
    fn record_conflicts<const R: usize, const W: usize>(
        _scratch: &mut Self::Scratch<R, W>,
        _reasons: [u32; 5],
    ) {
    }

    /// Bounded delay only when another attempt follows `record_attempt`.
    /// The count includes this conflict and starts at one per execution.
    fn retry_backoff<const R: usize, const W: usize>(
        _scratch: &Self::Scratch<R, W>,
        _reason: ConflictReason,
        _conflicts: u32,
    ) {
    }

    /// Snapshot the optional scan breakdown before [`Self::take_counters`]
    /// resets both it and the totals. This call does not reset anything.
    fn scan_details<const R: usize, const W: usize>(
        _scratch: &Self::Scratch<R, W>,
    ) -> Option<ScanDetails> {
        None
    }

    /// Snapshot the optional specialization counters without resetting them.
    fn specialization_details<const R: usize, const W: usize>(
        _scratch: &Self::Scratch<R, W>,
    ) -> Option<SpecializationDetails> {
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

    /// Backend and generated-code entry point for one attempt with empty logs.
    /// Applications use a worker or `bind(...).run(...)` from `stm_module!`.
    /// A direct call cannot check a handwritten body's effects or TIR budget.
    ///
    /// Even a failed start counts as an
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

/// Backend implementers expose a single live attempt to generated code here.
///
/// Applications use the worker or `bind(...).run(...)` generated by
/// `effect_stm::stm_module!`. A handwritten sequence of these public calls
/// bypasses the DSL's effect checks and TIR instruction budget.
///
/// Implementations must prevent duplication of the
/// guard. The caller commits only after a successful body and aborts on any
/// body failure, including read and write errors.
///
/// Both operations release acquired resources exactly once and leave scratch
/// reusable. Dropping an unfinished guard must have the same cleanup effect
/// as aborting. Normal failures must be handled explicitly because destructors
/// need not run when a panic terminates the process.
///
/// Backend examples showing why a completed attempt cannot be reused.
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
    /// Select an exclusively read-only attempt before any access. Generated
    /// executors may request log elision only for a verified bound within
    /// capacity and when no dependency or log inspection will follow. An
    /// implementation eliding reads must reject writes on this attempt.
    #[doc(hidden)]
    fn begin_read_only(&mut self, _elide_log: bool) {}

    /// Optional metadata hint. Slots may be invalid, duplicated, or unused.
    /// Never expose values, charge capacity or fail because of a hint.
    fn prefetch_reads(&mut self, _slots: &[usize]) {}

    /// Reads the latest pending write first, without using read capacity.
    /// Shared reads count distinct slots and must remain mutually consistent.
    /// Return [`Fault::ReadFull`] for a new shared read beyond capacity and
    /// [`Fault::OutOfBounds`] for any slot outside the store without panicking.
    fn read(&mut self, slot: usize) -> Result<u32, Fault>;

    /// Reads a slot expected to be the only read in this attempt.
    /// The hint may be wrong. All [`Self::read`] guarantees apply even
    /// when other reads or writes precede or follow this call.
    #[inline]
    fn read_single(&mut self, slot: usize) -> Result<u32, Fault> {
        self.read(slot)
    }

    /// Capture the active read prefix before a sequence of reads. Backends
    /// that ignore position hints need not track the prefix.
    #[inline]
    fn read_prefix_len(&self) -> usize {
        0
    }

    /// Reads a possible revisit in sequence, starting at [`Self::read_prefix_len`].
    /// Backends using positions advance the cursor once per call (including
    /// pending reads), saturating on overflow. All cursor values are valid
    /// hints. Check the active log length and slot before reusing a position.
    /// The same guarantees as [`Self::read`] apply on a miss.
    #[inline]
    fn read_revisit_next(&mut self, slot: usize, _cursor: &mut usize) -> Result<u32, Fault> {
        self.read(slot)
    }

    /// Like [`Self::read_revisit_next`], optionally reporting the actual
    /// position of this shared read in the active log for [`Self::write_revisit`].
    /// Always overwrite `last`. Set it to `usize::MAX` on error, on a pending
    /// write hit, or when no position is available. A duplicate can be far
    /// behind the prediction in `cursor`.
    #[inline]
    fn read_revisit_at(
        &mut self,
        slot: usize,
        cursor: &mut usize,
        last: &mut usize,
    ) -> Result<u32, Fault> {
        *last = usize::MAX;
        self.read_revisit_next(slot, cursor)
    }

    /// Buffers a write, replacing any earlier write to this slot while
    /// retaining the obligation to validate any earlier shared read.
    /// Return [`Fault::WriteFull`] for a new slot beyond capacity and
    /// [`Fault::OutOfBounds`] for any slot outside the store without panicking.
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault>;

    /// Buffers a write expected to follow a single read. The slot may
    /// differ, and any number of reads or writes may precede or follow
    /// this call. All [`Self::write`] guarantees apply.
    #[inline]
    fn write_after_single(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.write(slot, value)
    }

    /// Buffers a write with a hint about an earlier shared read. Accept any
    /// position, including `usize::MAX`. Check the active read prefix and slot
    /// before using the hint. All [`Self::write`] guarantees apply on both hits
    /// and misses.
    #[inline]
    fn write_revisit(&mut self, slot: usize, value: u32, _position: usize) -> Result<(), Fault> {
        self.write(slot, value)
    }

    /// Publishes all writes atomically or discards them all on failure.
    /// Complete all fallible checks before writing the first shared value.
    /// Only bounded, infallible stores and releases may follow that point.
    /// A read-only success consumes no update version.
    fn commit(self) -> Result<(), Fault>;

    /// Commits an attempt expected to have no pending writes. The hint may
    /// be wrong. All [`Self::commit`] guarantees apply even with pending writes.
    #[inline]
    fn commit_read_only(self) -> Result<(), Fault> {
        self.commit()
    }

    /// Discards all pending writes without changing shared values.
    fn abort(self);
}
