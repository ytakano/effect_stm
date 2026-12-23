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

pub struct Scratch<const R: usize, const W: usize> {
    reads: [Observation; R],
    writes: [Entry<u32>; W],
}

pub struct AdaptiveScratch<const R: usize, const W: usize> {
    logs: Scratch<R, W>,
    history: SsStmHistory,
}

impl Backend for SsStmAdaptive {
    const ID: &'static str = "ss-stm-adaptive";
    const PREFETCH_READS: bool = SsStm::PREFETCH_READS;
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = AdaptiveScratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        <SsStm as Backend>::Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        SsStm::init(initial)
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        SsStm::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> AdaptiveScratch<R, W> {
        AdaptiveScratch {
            logs: SsStm::scratch(),
            history: SsStmHistory::default(),
        }
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut AdaptiveScratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        SsStm::begin(store, &mut scratch.logs)
    }

    #[inline]
    fn record_attempt<const R: usize, const W: usize>(
        scratch: &mut AdaptiveScratch<R, W>,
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
        scratch: &AdaptiveScratch<R, W>,
        reason: ConflictReason,
        conflicts: u32,
    ) {
        for _ in 0..scratch.history.retry_spins(reason, conflicts) {
            core::hint::spin_loop();
        }
    }
}

impl Rebase for SsStmAdaptive {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        SsStm::rebase(store)
    }
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H: Observer, P: Policy> {
    hook: PhantomData<H>,
    policy: P,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W>,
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
        Scratch {
            reads: [Observation::default(); R],
            writes: [Entry::default(); W],
        }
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
        Ok(Tx {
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
        })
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

impl<const N: usize, const R: usize, const W: usize, H: Observer, P: Policy> Tx<'_, N, R, W, H, P> {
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

impl<const N: usize, const R: usize, const W: usize, H: Observer, P: Policy> Drop
    for Tx<'_, N, R, W, H, P>
{
    fn drop(&mut self) {
        self.rollback();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, P: Policy> Attempt
    for Tx<'_, N, R, W, H, P>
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
        for &slot in slots.iter().take(R) {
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
