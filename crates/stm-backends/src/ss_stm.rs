//! All successful hinted reads span the end of the prefetch pass. To extend
//! that snapshot, sample a new version first, then validate every old read.
//! A successful update serializes at the start of final validation, after
//! all reads and lock acquisitions. Every overlap matched at CAS or was
//! read under our early lock. Other reads still match during validation.

use crate::atomic::{self, Native, Observer};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Entry, Fault, Rebase, RebaseError};

const LOCKED: u32 = 1;
// The write log stores unlocked (even) versions or this sentinel.
const BLIND: u32 = u32::MAX;

/// Experimental fixed-size STM with per-cell versioned locks and an optional
/// pass over known read addresses. No clock or reader registration is shared.
pub type SsStm = Bounded<Native>;
/// Omit the last version hint so the final direct read can see a newer
/// value after revalidating the earlier reads. The caller chooses read order.
pub type SsStmLate = Bounded<Native, Late>;
/// Reserve the hinted single write target at the start of a retry.
/// Generated retry hints require a fixed store, a budget covering the full
/// path (at most 256 instructions), and one static write destination among
/// the first 16 direct reads of the initial straight-line prefix.
pub type SsStmEarly = Bounded<Native, Retry<true, false>>;
/// Issue eight spin hints on retries eligible for [`SsStmEarly`].
/// Lock at commit as in [`SsStm`].
pub type SsStmBackoff = Bounded<Native, Retry<false, true>>;
/// Issue eight spin hints before reserving the target as in [`SsStmEarly`].
pub type SsStmEarlyBackoff = Bounded<Native, Retry<true, true>>;
/// On retries eligible for [`SsStmEarly`], start with two spin hints after
/// the third conflict and double up to 32. Lock at commit as in [`SsStm`].
pub type SsStmGrowing = Bounded<Native, Growing>;
/// On retries eligible for [`SsStmEarly`] after a read conflict, issue
/// 2, 4, 8, 16 or 32 spin hints by total conflict count. Lock at commit.
pub type SsStmReadBackoff = Bounded<Native, ByReason<true, false>>;
/// Like [`SsStmReadBackoff`] after a write lock or validation conflict.
pub type SsStmWriteBackoff = Bounded<Native, ByReason<false, true>>;
/// Use the same delay after read, write lock and validation conflicts.
pub type SsStmBothBackoff = Bounded<Native, ByReason<true, true>>;

/// Like [`SsStm`], with worker-local backoff on retries eligible for
/// [`SsStmEarly`]. Reusing scratch preserves the score across requests.
pub struct SsStmAdaptive;
/// Vary the delay of [`SsStmAdaptive`] over a worker-local prime period.
/// [`Backend::seed_backoff`] selects a period by `seed % 23` (default seed
/// zero). Use consecutive seeds to give up to 23 workers distinct periods.
pub struct SsStmPrime;
/// Double the delay of [`SsStmAdaptive`], up to 64 spin hints.
pub struct SsStmDouble;
/// Like [`SsStmDouble`], with the physical slot of the failed check available
/// through [`Backend::last_conflict_slot`] until the next attempt begins.
pub struct SsStmDoubleConflict;
/// Like [`SsStmDoubleConflict`], extending the same worker-local history
/// and delay to transactions eligible for [`Backend::MULTI_WRITE_BACKOFF`].
/// All write locks are still acquired at commit.
pub struct SsStmMultiCellDouble;
/// Vary the delay of [`SsStmDouble`] as in [`SsStmPrime`], up to 96 hints.
pub struct SsStmDoublePrime;
/// Replace each delay of [`SsStmDouble`] with a fixed prime chosen per worker.
/// Use seed pairs (2k, 2k+1) to preserve the mean at each delay level.
pub struct SsStmPrimeTable;

/// History of eligible attempts, initially zero. To replay a request,
/// record every conflict (including the last), then any successful commit.
/// Other failures leave the score unchanged.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SsStmHistory(u8);

impl SsStmHistory {
    pub fn conflict(&mut self) {
        self.0 = (self.0 + 1).min(31);
    }

    pub fn success(&mut self) {
        self.0 = self.0.saturating_sub(2);
    }

    pub fn score(&self) -> u8 {
        self.0
    }

    /// Use the updated score for the retry after a read conflict.
    pub fn waits_on_read(&self) -> bool {
        self.0 >= 16
    }

    /// Write conflicts include both lock acquisition and validation.
    pub fn waits_on_write(&self) -> bool {
        self.0 >= 2
    }

    fn retry_spins(&self, reason: ConflictReason, conflicts: u32) -> u32 {
        reason_spins(
            reason,
            conflicts,
            self.waits_on_read(),
            self.waits_on_write(),
        )
    }
}

pub struct Bounded<H, P = ()>(PhantomData<(H, P)>);

// The baseline needs neither a retry flag nor an ownership check.
pub trait Policy: Default + Send + Sync + 'static {
    const ID: &'static str;
    const DEFER_LAST: bool = false;
    const EARLY: bool = false;
    const PREPARE_RETRY: bool = false;

    fn retry_spins(_reason: ConflictReason, _conflicts: u32) -> u32 {
        0
    }

    fn request_lock(&mut self, _: u32) -> bool {
        false
    }
}

impl Policy for () {
    const ID: &'static str = "ss-stm";
}

#[derive(Default)]
pub struct Late;

impl Policy for Late {
    const ID: &'static str = "ss-stm-late";
    const DEFER_LAST: bool = true;
}

#[derive(Default)]
pub struct ByReason<const READ: bool, const WRITE: bool>;

impl<const READ: bool, const WRITE: bool> Policy for ByReason<READ, WRITE> {
    const ID: &'static str = match (READ, WRITE) {
        (true, false) => "ss-stm-read-backoff",
        (false, true) => "ss-stm-write-backoff",
        (true, true) => "ss-stm-both-backoff",
        (false, false) => "ss-stm",
    };

    fn retry_spins(reason: ConflictReason, conflicts: u32) -> u32 {
        reason_spins(reason, conflicts, READ, WRITE)
    }
}

#[inline]
fn reason_spins(reason: ConflictReason, conflicts: u32, read: bool, write: bool) -> u32 {
    let wait = match reason {
        ConflictReason::Read => read,
        ConflictReason::WriteLock | ConflictReason::Validation => write,
        ConflictReason::Begin | ConflictReason::ClockReservation => false,
    };
    if wait && conflicts != 0 {
        1 << conflicts.min(5)
    } else {
        0
    }
}

#[derive(Default)]
pub struct Retry<const EARLY: bool, const BACKOFF: bool> {
    used: bool,
}

impl<const EARLY: bool, const BACKOFF: bool> Policy for Retry<EARLY, BACKOFF> {
    const ID: &'static str = match (EARLY, BACKOFF) {
        (true, false) => "ss-stm-early",
        (false, true) => "ss-stm-backoff",
        (true, true) => "ss-stm-early-backoff",
        (false, false) => "ss-stm",
    };
    const EARLY: bool = EARLY;
    const PREPARE_RETRY: bool = EARLY || BACKOFF;

    fn request_lock(&mut self, _: u32) -> bool {
        if self.used {
            return false;
        }
        self.used = true;
        if BACKOFF {
            for _ in 0..8 {
                core::hint::spin_loop();
            }
        }
        EARLY
    }
}

#[derive(Default)]
pub struct Growing {
    used: bool,
}

impl Growing {
    fn spins(conflicts: u32) -> u32 {
        match conflicts {
            0..=2 => 0,
            3..=6 => 2 << (conflicts - 3),
            _ => 32,
        }
    }
}

impl Policy for Growing {
    const ID: &'static str = "ss-stm-growing";
    const PREPARE_RETRY: bool = true;

    fn request_lock(&mut self, conflicts: u32) -> bool {
        if !self.used {
            self.used = true;
            for _ in 0..Self::spins(conflicts) {
                core::hint::spin_loop();
            }
        }
        false
    }
}

struct Cell {
    value: AtomicU32,
    version: AtomicU32,
}

pub struct Store<const N: usize> {
    cells: [Cell; N],
    // Keep distinct store addresses even for N = 0.
    _identity: u8,
}

#[derive(Clone, Copy, Default)]
struct Observation {
    slot: usize,
    version: u32,
    // Only commit can skip validation, after locking from this version.
    written: bool,
}

// The uninstrumented backends use the zero-sized implementation.
pub trait ConflictSlot: Copy {
    const EMPTY: Self;
    fn record(&mut self, slot: usize);
    fn slot(self) -> Option<usize>;
}

impl ConflictSlot for () {
    const EMPTY: Self = ();
    fn record(&mut self, _: usize) {}
    fn slot(self) -> Option<usize> {
        None
    }
}

impl ConflictSlot for usize {
    // Every recorded slot is strictly less than N.
    const EMPTY: Self = usize::MAX;
    fn record(&mut self, slot: usize) {
        *self = slot;
    }
    fn slot(self) -> Option<usize> {
        (self != Self::EMPTY).then_some(self)
    }
}

pub struct Scratch<const R: usize, const W: usize, C = ()> {
    conflict: C,
    reads: [Observation; R],
    writes: [Entry<u32>; W],
}

pub struct AdaptiveScratch<const R: usize, const W: usize, S = (), C = ()> {
    logs: Scratch<R, W, C>,
    history: SsStmHistory,
    sequence: S,
}

trait Sequence {
    fn seeded(seed: u32) -> Self;
    fn spins(&self, n: u32) -> u32;
}

impl Sequence for () {
    fn seeded(_: u32) -> Self {}

    fn spins(&self, n: u32) -> u32 {
        n
    }
}

const PERIODS: &[u16] = &[
    131, 137, 139, 149, 151, 157, 163, 167, 173, 179, 181, 191, 193, 197, 199, 211, 223, 227, 229,
    233, 239, 241, 251,
];

pub struct PrimeSequence {
    period: u16,
    phase: core::cell::Cell<u16>,
}

impl Sequence for PrimeSequence {
    fn seeded(seed: u32) -> Self {
        let period = PERIODS[(seed % PERIODS.len() as u32) as usize];
        let phase = (seed % u32::from(period)) * 97 % u32::from(period);
        Self {
            period,
            phase: core::cell::Cell::new(phase as u16),
        }
    }

    #[inline]
    fn spins(&self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        // A step of 53 visits each phase once and needs at most one subtraction.
        let mut phase = self.phase.get() + 53;
        if phase >= self.period {
            phase -= self.period;
        }
        self.phase.set(phase);

        // Pair opposite offsets with symmetric rounding, including half ties.
        // |d| <= 125 and n is even and bounded by 64.
        let d = i32::from(phase) - i32::from(self.period >> 1);
        let offset = (d * n as i32 + 128 - i32::from(d < 0)) >> 8;
        (n as i32 + offset) as u32
    }
}

pub struct PrimeTable([u8; 5]);

impl Sequence for PrimeTable {
    fn seeded(seed: u32) -> Self {
        const PAIRS: [[u8; 2]; 5] = [[3, 5], [5, 11], [13, 19], [23, 41], [61, 67]];
        // Bit zero complements the entire row. Bits 1..=4 vary its suffix.
        Self(core::array::from_fn(|i| {
            let bit = if i == 0 { 0 } else { seed >> i };
            PAIRS[i][((seed ^ bit) & 1) as usize]
        }))
    }

    #[inline]
    fn spins(&self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        // The doubled schedule has exactly five levels: 4, 8, 16, 32, 64.
        u32::from(self.0[n.trailing_zeros() as usize - 2])
    }
}

macro_rules! adaptive_backend {
    ($backend:ident, $id:literal, $scale:literal, $sequence:ty) => {
        adaptive_backend!($backend, $id, $scale, $sequence, ());
    };
    ($backend:ident, $id:literal, $scale:literal, $sequence:ty, $conflict:ty $(, multi_write = $multi:literal)?) => {
        impl $backend {
            #[inline]
            fn retry_spins<const R: usize, const W: usize>(
                scratch: &AdaptiveScratch<R, W, $sequence, $conflict>,
                reason: ConflictReason,
                conflicts: u32,
            ) -> u32 {
                let n = scratch.history.retry_spins(reason, conflicts) * $scale;
                scratch.sequence.spins(n)
            }
        }

        impl Backend for $backend {
            const ID: &'static str = $id;
            const PREFETCH_READS: bool = SsStm::PREFETCH_READS;
            $(const MULTI_WRITE_BACKOFF: bool = $multi;)?
            type Store<const N: usize> = Store<N>;
            type Scratch<const R: usize, const W: usize> =
                AdaptiveScratch<R, W, $sequence, $conflict>;
            type Tx<'a, const N: usize, const R: usize, const W: usize> =
                Tx<'a, N, R, W, Native, (), $conflict>;

            fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
                SsStm::init(initial)
            }

            fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
                SsStm::into_values(store)
            }

            fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
                AdaptiveScratch {
                    logs: Scratch::new(),
                    history: SsStmHistory::default(),
                    sequence: <$sequence>::seeded(0),
                }
            }

            fn seed_backoff<const R: usize, const W: usize>(
                scratch: &mut Self::Scratch<R, W>,
                seed: u32,
            ) {
                scratch.sequence = <$sequence>::seeded(seed);
            }

            fn begin<'a, const N: usize, const R: usize, const W: usize>(
                store: &'a Store<N>,
                scratch: &'a mut Self::Scratch<R, W>,
            ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
                Ok(Tx::new(store, &mut scratch.logs))
            }

            fn last_conflict_slot<const R: usize, const W: usize>(
                scratch: &Self::Scratch<R, W>,
            ) -> Option<usize> {
                scratch.logs.conflict.slot()
            }

            #[inline]
            fn record_attempt<const R: usize, const W: usize>(
                scratch: &mut Self::Scratch<R, W>,
                outcome: Result<(), Fault>,
            ) {
                match outcome {
                    Ok(()) => scratch.history.success(),
                    Err(Fault::Conflict(_)) => scratch.history.conflict(),
                    Err(_) => {}
                }
            }

            #[inline]
            fn retry_backoff_with_scratch<const R: usize, const W: usize>(
                scratch: &Self::Scratch<R, W>,
                reason: ConflictReason,
                conflicts: u32,
            ) {
                for _ in 0..Self::retry_spins(scratch, reason, conflicts) {
                    core::hint::spin_loop();
                }
            }
        }

        impl Rebase for $backend {
            fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
                SsStm::rebase(store)
            }
        }
    };
}

adaptive_backend!(SsStmAdaptive, "ss-stm-adaptive", 1, ());
adaptive_backend!(SsStmPrime, "ss-stm-prime", 1, PrimeSequence);
adaptive_backend!(SsStmDouble, "ss-stm-double", 2, ());
adaptive_backend!(SsStmDoubleConflict, "ss-stm-double-conflict", 2, (), usize);
adaptive_backend!(
    SsStmMultiCellDouble,
    "ss-stm-multi-cell-double",
    2,
    (),
    usize,
    multi_write = true
);
adaptive_backend!(SsStmDoublePrime, "ss-stm-double-prime", 2, PrimeSequence);
adaptive_backend!(SsStmPrimeTable, "ss-stm-prime-table", 2, PrimeTable);

pub struct Tx<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    P: Policy,
    C: ConflictSlot = (),
> {
    hook: PhantomData<H>,
    policy: P,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, C>,
    read_len: usize,
    write_len: usize,
    seen: u64,
    // Unused hints occupy reads[next..end]. Consuming a duplicate or
    // a pending write can leave a gap after the active read prefix.
    next: usize,
    end: usize,
    acquired: usize,
}

impl<H: Observer, P: Policy> Backend for Bounded<H, P> {
    const ID: &'static str = P::ID;
    const PREFETCH_READS: bool = true;
    const PREPARE_RETRY: bool = P::PREPARE_RETRY;
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, P>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            cells: initial.map(|value| Cell {
                value: AtomicU32::new(value),
                version: AtomicU32::new(0),
            }),
            _identity: 0,
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(|cell| cell.value.into_inner())
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W> {
        Scratch::new()
    }

    #[inline]
    fn retry_backoff(reason: ConflictReason, conflicts: u32) {
        for _ in 0..P::retry_spins(reason, conflicts) {
            core::hint::spin_loop();
        }
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
    ) -> Result<Tx<'a, N, R, W, H, P>, Fault> {
        Ok(Tx::new(store, scratch))
    }
}

impl<const R: usize, const W: usize, C: ConflictSlot> Scratch<R, W, C> {
    fn new() -> Self {
        Self {
            conflict: C::EMPTY,
            reads: [Observation::default(); R],
            writes: [Entry::default(); W],
        }
    }
}

impl<H: Observer, P: Policy> Rebase for Bounded<H, P> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        if store
            .cells
            .iter()
            .any(|cell| atomic::load::<Native>(&cell.version) & LOCKED != 0)
        {
            return Err(RebaseError::Locked);
        }
        for cell in &store.cells {
            atomic::reset(&cell.version, 0);
        }
        Ok(())
    }
}

impl<'a, const N: usize, const R: usize, const W: usize, H: Observer, P: Policy, C: ConflictSlot>
    Tx<'a, N, R, W, H, P, C>
{
    fn new(store: &'a Store<N>, scratch: &'a mut Scratch<R, W, C>) -> Self {
        scratch.conflict = C::EMPTY;
        Self {
            hook: PhantomData,
            policy: P::default(),
            store,
            scratch,
            read_len: 0,
            write_len: 0,
            seen: 0,
            next: 0,
            end: 0,
            acquired: 0,
        }
    }

    fn lock_writes(&mut self) -> Result<(), Fault> {
        let writes = &mut self.scratch.writes[..self.write_len];
        writes.sort_unstable_by_key(|write| write.slot);
        for write in writes {
            let word = &self.store.cells[write.slot].version;
            let old = if write.metadata == BLIND {
                atomic::load::<H>(word)
            } else {
                write.metadata
            };
            if old & LOCKED != 0 || atomic::cas::<H>(word, old, old | LOCKED).is_err() {
                self.scratch.conflict.record(write.slot);
                return Err(Fault::Conflict(ConflictReason::WriteLock));
            }
            write.metadata = old;
            self.acquired += 1;
            old.checked_add(2).ok_or(Fault::VersionExhausted)?;
        }

        Ok(())
    }

    fn prepare(&mut self) -> Result<(), Fault> {
        if P::EARLY && self.acquired != 0 {
            self.scratch.writes[0]
                .metadata
                .checked_add(2)
                .ok_or(Fault::VersionExhausted)?;
        } else {
            self.lock_writes()?;
        }
        for read in &self.scratch.reads[..self.read_len] {
            // Only commit-time locks set written. Early reads keep the lock
            // bit in the observation, including during snapshot extension.
            if !read.written
                && atomic::load::<H>(&self.store.cells[read.slot].version) != read.version
            {
                self.scratch.conflict.record(read.slot);
                return Err(Fault::Conflict(ConflictReason::Validation));
            }
        }
        Ok(())
    }

    fn rollback(&mut self) {
        for write in &self.scratch.writes[..self.acquired] {
            atomic::store::<H>(&self.store.cells[write.slot].version, write.metadata);
        }
        self.acquired = 0;
    }

    fn extend_snapshot(&mut self, cell: &Cell) -> Result<u32, Fault> {
        // A new observation can overwrite any remaining hint. Even reads
        // with pending writes must span this new version load.
        self.end = 0;
        let version = atomic::load::<H>(&cell.version);
        for read in &self.scratch.reads[..self.read_len] {
            if atomic::load::<H>(&self.store.cells[read.slot].version) != read.version {
                self.scratch.conflict.record(read.slot);
                return Err(Fault::Conflict(ConflictReason::Read));
            }
        }
        Ok(version)
    }

    fn write_other(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if let Some(write) = self.scratch.writes[..self.write_len]
            .iter_mut()
            .find(|write| write.slot == slot)
        {
            write.value = value;
            return Ok(());
        }
        let write = self
            .scratch
            .writes
            .get_mut(self.write_len)
            .ok_or(Fault::WriteFull)?;
        let metadata = self.scratch.reads[..self.read_len]
            .iter_mut()
            .find(|read| read.slot == slot)
            .map_or(BLIND, |read| {
                read.written = true;
                read.version
            });
        *write = Entry {
            slot,
            value,
            metadata,
        };
        self.write_len += 1;
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, P: Policy, C: ConflictSlot> Drop
    for Tx<'_, N, R, W, H, P, C>
{
    fn drop(&mut self) {
        self.rollback();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, P: Policy, C: ConflictSlot>
    Attempt for Tx<'_, N, R, W, H, P, C>
{
    fn prepare_retry(&mut self, slot: usize, conflicts: u32) -> Result<(), Fault> {
        if self.read_len != 0
            || self.write_len != 0
            || self.end != 0
            || !self.policy.request_lock(conflicts)
        {
            return Ok(());
        }
        let (Some(cell), Some(write)) =
            (self.store.cells.get(slot), self.scratch.writes.first_mut())
        else {
            return Ok(());
        };
        let old = atomic::load::<H>(&cell.version);
        if old & LOCKED != 0 || atomic::cas::<H>(&cell.version, old, old | LOCKED).is_err() {
            self.scratch.conflict.record(slot);
            return Err(Fault::Conflict(ConflictReason::WriteLock));
        }
        // Keep rollback metadata in the first entry. It remains invisible
        // to reads until an actual write advances write_len.
        write.slot = slot;
        write.metadata = old;
        self.acquired = 1;
        Ok(())
    }

    fn prefetch_reads(&mut self, slots: &[usize]) {
        // Replacing a snapshot after the first observation would require
        // validating that observation against the new snapshot.
        if self.read_len != 0 {
            return;
        }
        self.next = 0;
        self.end = 0;
        // Leave the last hinted read to extend_snapshot. A short log can
        // already truncate the prefix, in which case keep all usable hints.
        let count = slots.len().saturating_sub(usize::from(P::DEFER_LAST));
        for &slot in slots.iter().take(R.min(count)) {
            if let Some(cell) = self.store.cells.get(slot) {
                self.scratch.reads[self.end] = Observation {
                    slot,
                    version: atomic::load::<H>(&cell.version),
                    written: false,
                };
                self.end += 1;
            }
        }
    }

    #[inline]
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
        let hinted = self.next < self.end && self.scratch.reads[self.next].slot == slot;
        if let Some(write) = self.scratch.writes[..self.write_len]
            .iter()
            .find(|write| write.slot == slot)
        {
            self.next += usize::from(hinted);
            return Ok(write.value);
        }
        // A clear bit proves absence. On a collision check the actual slot.
        let bit = 1u64.wrapping_shl(slot as u32);
        let repeated = self.seen & bit != 0
            && self.scratch.reads[..self.read_len]
                .iter()
                .any(|read| read.slot == slot);
        if self.read_len == R && !repeated {
            return Err(Fault::ReadFull);
        }
        let version = if hinted {
            self.scratch.reads[self.next].version
        } else {
            self.extend_snapshot(cell)?
        };
        let value = atomic::candidate::<H>(slot, &cell.value);
        let owned = P::EARLY && self.acquired != 0 && self.scratch.writes[0].slot == slot;
        if (version & LOCKED != 0 && !owned) || atomic::load::<H>(&cell.version) != version {
            self.scratch.conflict.record(slot);
            return Err(Fault::Conflict(ConflictReason::Read));
        }
        // Versions cannot wrap. A repeat is covered by the common hint
        // snapshot or by extend_snapshot's validation of the original read.
        if !repeated {
            if !hinted || self.read_len != self.next {
                self.scratch.reads[self.read_len] = Observation {
                    slot,
                    version,
                    written: false,
                };
            }
            self.read_len += 1;
            self.seen |= bit;
        }
        self.next += usize::from(hinted);
        Ok(value)
    }

    #[inline]
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        if P::EARLY && self.acquired != 0 {
            let write = &mut self.scratch.writes[0];
            if write.slot != slot {
                return Err(if self.write_len == W {
                    Fault::WriteFull
                } else {
                    Fault::Conflict(ConflictReason::WriteLock)
                });
            }
            write.value = value;
            self.write_len = 1;
            return Ok(());
        }
        // A blind write cannot later enter the read set: pending writes
        // win on every read. So an unmarked match is always a new write.
        let index = self.write_len;
        if index < self.read_len && index < W {
            let read = &mut self.scratch.reads[index];
            if read.slot == slot && !read.written {
                read.written = true;
                self.scratch.writes[index] = Entry {
                    slot,
                    value,
                    metadata: read.version,
                };
                self.write_len += 1;
                return Ok(());
            }
        }
        self.write_other(slot, value)
    }

    fn commit(mut self) -> Result<(), Fault> {
        if self.write_len == 0 {
            if P::EARLY {
                self.rollback();
            }
            return Ok(());
        }
        if let Err(fault) = self.prepare() {
            self.rollback();
            return Err(fault);
        }
        // All indices and increments were checked before publication.
        let writes = &self.scratch.writes[..self.write_len];
        for write in writes {
            atomic::store::<H>(&self.store.cells[write.slot].value, write.value);
        }
        for write in writes {
            atomic::store::<H>(&self.store.cells[write.slot].version, write.metadata + 2);
        }
        self.acquired = 0;
        Ok(())
    }

    fn abort(mut self) {
        self.rollback();
    }
}

#[cfg(test)]
mod tests;
