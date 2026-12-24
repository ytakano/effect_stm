//! Successful hinted reads span the end of the prefetch pass. To extend
//! that snapshot, sample a new version first, then validate every old read.
//! A successful update serializes at the start of final validation. Every
//! overlap matched at CAS and all remaining observations still match.

use super::version::{self, AtomicVersion, Version};
use crate::atomic::{self, Native, Observer};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{
    Attempt, AttemptAccess, AttemptLog, AttemptOutcome, Backend, BranchWrites, ConflictReason,
    Fault, Rebase, RebaseError,
};

const LOCKED: Version = 1;

/// Fixed-size STM with per-cell versioned locks and worker-local retry delays.
pub type SsStm = Bounded<Native, History>;
/// The same read and commit protocol without contention history or delays.
pub type SsStmBase = Bounded<Native, ()>;

pub struct Bounded<H, P>(PhantomData<(H, P)>);

pub trait Backoff: Default + Send + Sync + 'static {
    const ID: &'static str;
    const ENABLED: bool;
    fn record(&mut self, outcome: AttemptOutcome);
    fn spins(&self, reason: ConflictReason, conflicts: u32) -> u32;
}

impl Backoff for () {
    const ID: &'static str = backend_id!("ss-stm-base", Version, false);
    const ENABLED: bool = false;
    fn record(&mut self, _: AttemptOutcome) {}
    fn spins(&self, _: ConflictReason, _: u32) -> u32 {
        0
    }
}

#[derive(Default)]
pub struct History(u8);

impl Backoff for History {
    const ID: &'static str = backend_id!("ss-stm", Version, false);
    const ENABLED: bool = true;

    fn record(&mut self, outcome: AttemptOutcome) {
        match outcome {
            AttemptOutcome::Committed => self.0 = self.0.saturating_sub(2),
            AttemptOutcome::Conflict(_) => self.0 = (self.0 + 1).min(31),
            AttemptOutcome::Aborted => {}
        }
    }

    fn spins(&self, reason: ConflictReason, conflicts: u32) -> u32 {
        let wait = match reason {
            ConflictReason::Read => self.0 >= 16,
            ConflictReason::WriteLock | ConflictReason::Validation => self.0 >= 2,
            ConflictReason::Begin | ConflictReason::ClockReservation => false,
        };
        if wait && conflicts != 0 {
            2 << conflicts.min(5)
        } else {
            0
        }
    }
}

struct Cell {
    value: AtomicU32,
    version: AtomicVersion,
}

pub struct Store<const N: usize> {
    cells: [Cell; N],
    // Keep distinct store addresses even for N = 0.
    _identity: u8,
}

impl SsStm {
    /// Byte offsets of the value and version used by the benchmark layout audit.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            let base = core::mem::offset_of!(Store<N>, cells) + slot * size_of::<Cell>();
            (
                base + core::mem::offset_of!(Cell, value),
                Some(base + core::mem::offset_of!(Cell, version)),
            )
        })
    }
}

#[derive(Clone, Copy, Default)]
struct Observation {
    slot: usize,
    version: Version,
    locked: bool,
}

#[derive(Clone, Copy, Default)]
struct Write {
    slot: usize,
    value: u32,
    // Index in the retained read prefix, or usize::MAX for a blind write.
    read: usize,
    old: Version,
}

pub struct Scratch<const R: usize, const W: usize, P> {
    history: P,
    conflict: usize,
    reads: [Observation; R],
    writes: [Write; W],
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H: Observer, P> {
    hook: PhantomData<H>,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, P>,
    read_len: usize,
    write_len: usize,
    seen: u64,
    // Unused hints occupy reads[next..end]. Consuming a duplicate or
    // pending write can leave a gap after the active read prefix.
    next: usize,
    end: usize,
    acquired: usize,
}

impl<H: Observer, P: Backoff> Backend for Bounded<H, P> {
    const ID: &'static str = P::ID;
    const PREFETCH_READS: bool = true;
    const RETRY_BACKOFF: bool = P::ENABLED;
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, P>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, P>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            cells: initial.map(|value| Cell {
                value: AtomicU32::new(value),
                version: AtomicVersion::new(0),
            }),
            _identity: 0,
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(|cell| cell.value.into_inner())
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W, P> {
        Scratch {
            history: P::default(),
            conflict: usize::MAX,
            reads: [Observation::default(); R],
            writes: [Write::default(); W],
        }
    }

    fn record_attempt<const R: usize, const W: usize>(
        scratch: &mut Scratch<R, W, P>,
        outcome: AttemptOutcome,
    ) {
        scratch.history.record(outcome);
    }

    fn retry_backoff<const R: usize, const W: usize>(
        scratch: &Scratch<R, W, P>,
        reason: ConflictReason,
        conflicts: u32,
    ) {
        for _ in 0..scratch.history.spins(reason, conflicts) {
            core::hint::spin_loop();
        }
    }

    fn last_conflict_slot<const R: usize, const W: usize>(
        scratch: &Scratch<R, W, P>,
    ) -> Option<usize> {
        (scratch.conflict != usize::MAX).then_some(scratch.conflict)
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, P>,
    ) -> Result<Tx<'a, N, R, W, H, P>, Fault> {
        scratch.conflict = usize::MAX;
        Ok(Tx {
            hook: PhantomData,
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

#[cfg(feature = "test-hooks")]
impl<H: Observer, P: Backoff> crate::model::FixedFixture for Bounded<H, P> {
    type Instrumented<T: Observer> = Bounded<T, P>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N> {
        let store = Self::init(initial);
        // Two more publications fit independently on every cell.
        for cell in &store.cells {
            version::reset(&cell.version, Version::MAX - 5);
            debug_assert_eq!(version::image(&cell.version) & 1, 0);
        }
        store
    }
}

impl<H: Observer, P: Backoff> Rebase for Bounded<H, P> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        if store
            .cells
            .iter()
            .any(|cell| version::load::<Native>(&cell.version) & LOCKED != 0)
        {
            return Err(RebaseError::Locked);
        }
        for cell in &store.cells {
            version::reset(&cell.version, 0);
        }
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, P> Tx<'_, N, R, W, H, P> {
    fn prepare(&mut self) -> Result<(), Fault> {
        let limit = Version::MAX - 1;
        #[cfg(any(test, feature = "test-hooks"))]
        let limit = version::limit::<H>(limit);
        let writes = &mut self.scratch.writes[..self.write_len];
        writes.sort_unstable_by_key(|write| write.slot);
        for write in writes {
            let word = &self.store.cells[write.slot].version;
            let read = self.scratch.reads.get_mut(write.read);
            let old = match &read {
                Some(read) => read.version,
                None => version::load::<H>(word),
            };
            if old & LOCKED != 0 || version::cas::<H>(word, old, old | LOCKED).is_err() {
                self.scratch.conflict = write.slot;
                return Err(Fault::Conflict(ConflictReason::WriteLock));
            }
            write.old = old;
            self.acquired += 1;
            if old.checked_add(2).is_none_or(|next| next > limit) {
                return Err(Fault::VersionExhausted);
            }
            // Only surviving writes can discharge a validation obligation.
            if let Some(read) = read {
                read.locked = true;
            }
        }
        self.validate(ConflictReason::Validation)
    }

    fn validate(&mut self, reason: ConflictReason) -> Result<(), Fault> {
        for read in &self.scratch.reads[..self.read_len] {
            if !read.locked
                && version::load::<H>(&self.store.cells[read.slot].version) != read.version
            {
                self.scratch.conflict = read.slot;
                return Err(Fault::Conflict(reason));
            }
        }
        Ok(())
    }

    fn rollback(&mut self) {
        for write in &self.scratch.writes[..self.acquired] {
            version::store::<H>(&self.store.cells[write.slot].version, write.old);
        }
        self.acquired = 0;
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, P> Drop
    for Tx<'_, N, R, W, H, P>
{
    fn drop(&mut self) {
        self.rollback();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, P> Attempt
    for Tx<'_, N, R, W, H, P>
{
    fn prefetch_reads(&mut self, slots: &[usize]) {
        if self.read_len != 0 {
            return;
        }
        self.next = 0;
        self.end = 0;
        for &slot in slots.iter().take(R) {
            if let Some(cell) = self.store.cells.get(slot) {
                self.scratch.reads[self.end] = Observation {
                    slot,
                    version: version::load::<H>(&cell.version),
                    locked: false,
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
            .find(|w| w.slot == slot)
        {
            self.next += usize::from(hinted);
            return Ok(write.value);
        }
        // A clear bit proves absence. On a collision check the actual slot.
        let bit = 1u64.wrapping_shl(slot as u32);
        let repeated = self.seen & bit != 0
            && self.scratch.reads[..self.read_len]
                .iter()
                .any(|r| r.slot == slot);
        if self.read_len == R && !repeated {
            return Err(Fault::ReadFull);
        }
        let version = if hinted {
            self.scratch.reads[self.next].version
        } else {
            // Even reads with pending writes must span this new version load.
            self.end = 0;
            let version = version::load::<H>(&cell.version);
            self.validate(ConflictReason::Read)?;
            version
        };
        let value = atomic::candidate::<H>(slot, &cell.value);
        if version & LOCKED != 0 || version::load::<H>(&cell.version) != version {
            self.scratch.conflict = slot;
            return Err(Fault::Conflict(ConflictReason::Read));
        }
        if !repeated {
            if !hinted || self.read_len != self.next {
                self.scratch.reads[self.read_len] = Observation {
                    slot,
                    version,
                    locked: false,
                };
            }
            self.read_len += 1;
            self.seen |= bit;
        }
        self.next += usize::from(hinted);
        Ok(value)
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        if let Some(write) = self.scratch.writes[..self.write_len]
            .iter_mut()
            .find(|w| w.slot == slot)
        {
            write.value = value;
            return Ok(());
        }
        let write = self
            .scratch
            .writes
            .get_mut(self.write_len)
            .ok_or(Fault::WriteFull)?;
        // A pending blind write cannot subsequently enter the read set.
        let bit = 1u64.wrapping_shl(slot as u32);
        let read = if self.seen & bit == 0 {
            usize::MAX
        } else {
            self.scratch.reads[..self.read_len]
                .iter()
                .position(|r| r.slot == slot)
                .unwrap_or(usize::MAX)
        };
        *write = Write {
            slot,
            value,
            read,
            old: 0,
        };
        self.write_len += 1;
        Ok(())
    }

    fn commit(mut self) -> Result<(), Fault> {
        if self.write_len == 0 {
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
            version::store::<H>(&self.store.cells[write.slot].version, write.old + 2);
        }
        self.acquired = 0;
        Ok(())
    }

    fn abort(mut self) {
        self.rollback();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, P> AttemptAccess
    for Tx<'_, N, R, W, H, P>
{
    fn read_slot(&self, index: usize) -> Option<usize> {
        self.scratch.reads[..self.read_len]
            .get(index)
            .map(|r| r.slot)
    }
    fn write_slot(&self, index: usize) -> Option<usize> {
        self.scratch.writes[..self.write_len]
            .get(index)
            .map(|w| w.slot)
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, P> AttemptLog
    for Tx<'_, N, R, W, H, P>
{
    fn read_count(&self) -> usize {
        self.read_len
    }
    fn write_count(&self) -> usize {
        self.write_len
    }
    fn access(&self) -> Option<&(impl AttemptAccess + ?Sized)> {
        Some(self)
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, P> BranchWrites
    for Tx<'_, N, R, W, H, P>
{
    fn save_writes(&self, dst: &mut [u32]) -> Option<usize> {
        let dst = dst.get_mut(..self.write_len)?;
        for (value, write) in dst.iter_mut().zip(&self.scratch.writes) {
            *value = write.value;
        }
        Some(self.write_len)
    }
    fn restore_writes(&mut self, saved: &[u32]) -> bool {
        if saved.len() > self.write_len {
            return false;
        }
        for (write, &value) in self.scratch.writes.iter_mut().zip(saved) {
            write.value = value;
        }
        self.write_len = saved.len();
        true
    }
}

#[cfg(test)]
#[path = "ss_stm/tests.rs"]
mod tests;
