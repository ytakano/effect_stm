//! Successful hinted reads span the end of the prefetch pass. To extend
//! that snapshot, sample a new version first, then validate every old read.
//! A successful update serializes at the start of final validation. Every
//! overlap matched at CAS and all remaining observations still match.

use super::version::{self, AtomicVersion, Version};
use crate::atomic::{self, Native, Observer};
use crate::controlled::{Controllable, Held, Region};
use crate::diagnostics::ss::{Counts, Diagnostics, validation};
use crate::layout::{Destinations, Layout, Segments, Slot};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{
    Attempt, AttemptAccess, AttemptLog, AttemptOutcome, Backend, BranchWrites, ConflictReason,
    Fault, Rebase, RebaseError,
};
use stm_spi::{Counters, SegmentGuard, SegmentedBackend, SegmentedRebase};

const LOCKED: Version = 1;

/// STM with per-cell versioned locks and worker-local retry delays.
pub type SsStm = Bounded<Native, History>;
/// The same read and commit protocol without contention history or delays.
pub type SsStmBase = Bounded<Native, ()>;

/// Counts CAS attempts, snapshot and commit validation passes, and entries
/// inspected during log lookups and validation.
pub type SsStmWithCounters = Bounded<Native, History, Counts>;

pub struct Bounded<H, P, D = ()>(PhantomData<(H, P, D)>);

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

pub struct Cell {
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

impl Slot for Write {
    fn slot(&self) -> usize {
        self.slot
    }
}

pub struct Scratch<const R: usize, const W: usize, P, D> {
    counts: D,
    history: P,
    conflict: usize,
    reads: [Observation; R],
    writes: [Write; W],
}

pub struct Tx<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    P,
    D: Diagnostics,
    L: Layout<Cell> = (),
    G: Region = (),
> {
    control: G,
    layout: L,
    hook: PhantomData<H>,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, P, D>,
    read_len: usize,
    write_len: usize,
    // Zero for the empty prefix. A matching bound still requires a lookup.
    #[cfg(feature = "ss-ordered")]
    max_write_slot: usize,
    #[cfg(test)]
    used_first: bool,
    #[cfg(all(test, feature = "ss-pair-ro"))]
    used_pair: bool,
    seen: u64,
    // Unused hints occupy reads[next..end]. Consuming a duplicate or
    // pending write can leave a gap after the active read prefix.
    next: usize,
    end: usize,
    acquired: usize,
}

impl<H: Observer, P: Backoff, D: Diagnostics> Backend for Bounded<H, P, D> {
    const ID: &'static str = if D::ENABLED {
        backend_id!("ss-stm", Version, true)
    } else {
        P::ID
    };
    const PREFETCH_READS: bool = true;
    const RETRY_BACKOFF: bool = P::ENABLED;
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, P, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, P, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            cells: initial.map(Self::init_cell),
            _identity: 0,
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(Self::into_value)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W, P, D> {
        Scratch {
            history: P::default(),
            counts: D::default(),
            conflict: usize::MAX,
            reads: [Observation::default(); R],
            writes: [Write::default(); W],
        }
    }

    fn scan_details<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
    ) -> Option<stm_spi::ScanDetails> {
        scratch.counts.snapshot()
    }

    #[cfg(feature = "conflict-diagnostic")]
    fn record_conflicts<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
        reasons: [u32; 5],
    ) {
        scratch.counts.record_conflicts(reasons);
    }

    fn specialization_details<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
    ) -> Option<stm_spi::SpecializationDetails> {
        scratch.counts.specialization()
    }

    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Scratch<R, W, P, D>,
    ) -> Option<Counters> {
        scratch.counts.take()
    }

    fn record_attempt<const R: usize, const W: usize>(
        scratch: &mut Scratch<R, W, P, D>,
        outcome: AttemptOutcome,
    ) {
        scratch.history.record(outcome);
    }

    fn retry_backoff<const R: usize, const W: usize>(
        scratch: &Scratch<R, W, P, D>,
        reason: ConflictReason,
        conflicts: u32,
    ) {
        for _ in 0..scratch.history.spins(reason, conflicts) {
            core::hint::spin_loop();
        }
    }

    fn last_conflict_slot<const R: usize, const W: usize>(
        scratch: &Scratch<R, W, P, D>,
    ) -> Option<usize> {
        (scratch.conflict != usize::MAX).then_some(scratch.conflict)
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, P, D>,
    ) -> Result<Tx<'a, N, R, W, H, P, D>, Fault> {
        Ok(Tx::begin(store, scratch, ()))
    }
}

impl<C: stm_spi::LocalControl, H: Observer, P: Backoff, D: Diagnostics> Controllable<C>
    for Bounded<H, P, D>
{
    type ControlledTx<'a, const N: usize, const R: usize, const W: usize> =
        Tx<'a, N, R, W, H, P, D, (), Held<C>>;

    fn begin_controlled<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::ControlledTx<'a, N, R, W>, Fault> {
        Ok(Tx::begin(store, scratch, ()))
    }
}

impl<H: Observer, P: Backoff, D: Diagnostics> SegmentedBackend for Bounded<H, P, D> {
    type Cell = Cell;
    fn init_cell(value: u32) -> Cell {
        Cell {
            value: AtomicU32::new(value),
            version: AtomicVersion::new(0),
        }
    }
    fn into_value(cell: Cell) -> u32 {
        cell.value.into_inner()
    }
    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<Cell>> =
        Tx<'a, N, R, W, H, P, D, Segments<G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Cell>,
    >(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, P, D>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        Ok(Tx::begin(store, scratch, Segments(guard)))
    }
}

impl<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    P,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Tx<'a, N, R, W, H, P, D, L, G>
{
    fn begin(store: &'a Store<N>, scratch: &'a mut Scratch<R, W, P, D>, layout: L) -> Self {
        scratch.counts.count(|d| &mut d.attempts);
        scratch.conflict = usize::MAX;
        Self {
            control: G::default(),
            layout,
            hook: PhantomData,
            store,
            scratch,
            read_len: 0,
            write_len: 0,
            #[cfg(feature = "ss-ordered")]
            max_write_slot: 0,
            #[cfg(test)]
            used_first: false,
            #[cfg(all(test, feature = "ss-pair-ro"))]
            used_pair: false,
            seen: 0,
            next: 0,
            end: 0,
            acquired: 0,
        }
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, P: Backoff, D: Diagnostics> crate::model::FixedFixture for Bounded<H, P, D> {
    type Instrumented<T: Observer> = Bounded<T, P, D>;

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

impl<H: Observer, P: Backoff, D: Diagnostics> Rebase for Bounded<H, P, D> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        Self::check_segment(&store.cells, false)?;
        Self::reset_segment(&mut store.cells);
        Ok(())
    }
}

impl<H: Observer, P: Backoff, D: Diagnostics> SegmentedRebase for Bounded<H, P, D> {
    fn fixed_word<const N: usize>(store: &mut Store<N>, slot: usize) -> Option<u32> {
        Some(atomic::load::<Native>(&store.cells.get(slot)?.value))
    }
    fn check_segment(cells: &[Cell], prepared: bool) -> Result<(), RebaseError> {
        for cell in cells {
            let word = version::load::<Native>(&cell.version);
            if word & LOCKED != 0 {
                return Err(RebaseError::Locked);
            }
            if prepared && word != 0 {
                return Err(RebaseError::Mismatch);
            }
        }
        Ok(())
    }
    fn reset_segment(cells: &mut [Cell]) {
        for cell in cells {
            version::reset(&cell.version, 0);
        }
    }
}

/// Fresh cell with its low lock bit set for maintenance rejection tests.
#[cfg(feature = "test-hooks")]
pub fn ss_stm_locked_cell(value: u32) -> Cell {
    Cell {
        value: AtomicU32::new(value),
        version: AtomicVersion::new(3),
    }
}

/// Noninitial versions and a locked last cell for all-or-nothing rebase tests.
#[cfg(feature = "test-hooks")]
pub fn ss_stm_locked_prefix<const N: usize>(initial: [u32; N]) -> Store<N> {
    let store = SsStm::init(initial);
    for (i, cell) in store.cells.iter().enumerate() {
        version::reset(&cell.version, 2 | Version::from(i + 1 == N));
    }
    store
}

/// A fresh cell whose next commit would wrap its version.
#[cfg(feature = "test-hooks")]
pub fn ss_stm_exhausted_cell(value: u32) -> Cell {
    Cell {
        value: AtomicU32::new(value),
        version: AtomicVersion::new(Version::MAX - 1),
    }
}

/// Start only the chosen slot at the last even version.
#[cfg(feature = "test-hooks")]
pub fn ss_stm_exhausted_prefix<const N: usize>(initial: [u32; N], slot: usize) -> Store<N> {
    let mut store = SsStm::init(initial);
    store.cells[slot] = ss_stm_exhausted_cell(initial[slot]);
    store
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, P: Backoff, D: Diagnostics> crate::model::SegmentFixture for Bounded<H, P, D> {
    fn near_limit<const N: usize>(initial: [u32; N]) -> Store<N> {
        <Self as crate::model::FixedFixture>::near_boundary(initial)
    }
    fn fixed_image<const N: usize>(store: &Store<N>) -> (u64, [(u32, u64); N]) {
        (0, store.cells.each_ref().map(Self::cell_image))
    }
    fn cell_image(cell: &Cell) -> (u32, u64) {
        (
            atomic::load::<Native>(&cell.value),
            version::image(&cell.version),
        )
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    P,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Tx<'_, N, R, W, H, P, D, L, G>
{
    fn prepare(&mut self) -> Result<(), Fault> {
        let limit = Version::MAX - 1;
        #[cfg(any(test, feature = "test-hooks"))]
        let limit = version::limit::<H>(limit);
        let writes = &mut self.scratch.writes[..self.write_len];
        writes.sort_unstable_by_key(|write| write.slot);
        self.control.enter();
        for write in writes {
            let cell = self.layout.get(&self.store.cells, write.slot)?;
            let word = &cell.version;
            let read = self.scratch.reads.get_mut(write.read);
            let old = match &read {
                Some(read) => read.version,
                None => version::load::<H>(word),
            };
            if old & LOCKED != 0 || {
                self.scratch.counts.cas();
                version::cas::<H>(word, old, old | LOCKED).is_err()
            } {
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
        Self::validate::<false>(&self.layout, self.store, self.scratch, self.read_len)
    }

    fn validate<const READING: bool>(
        layout: &L,
        store: &Store<N>,
        scratch: &mut Scratch<R, W, P, D>,
        read_len: usize,
    ) -> Result<(), Fault> {
        let reason = if READING {
            ConflictReason::Read
        } else {
            ConflictReason::Validation
        };
        scratch.counts.validation();
        scratch.counts.call(validation(reason));
        for read in &scratch.reads[..read_len] {
            scratch.counts.entry(validation(reason));
            // Only prepare sets locked, after a successful CAS. Read-time
            // validation can check every observation, even a pending write.
            if !(READING && cfg!(feature = "ss-pair-ro")) && read.locked {
                continue;
            }
            scratch.counts.count(|d| &mut d.rechecked_versions);
            if version::load::<H>(&layout.get(&store.cells, read.slot)?.version) != read.version {
                scratch.conflict = read.slot;
                return Err(Fault::Conflict(reason));
            }
        }
        Ok(())
    }

    fn rollback(&mut self) {
        for write in &self.scratch.writes[..self.acquired] {
            version::store::<H>(
                &self
                    .layout
                    .get(&self.store.cells, write.slot)
                    .expect("acquired lock remains pinned")
                    .version,
                write.old,
            );
        }
        self.acquired = 0;
    }

    // Keep the W-sized pin arrays out of single-write segmented commits.
    #[cfg(feature = "ss-pair-ro")]
    #[inline(never)]
    fn publish_many(&mut self) -> Result<(), Fault> {
        self.publish::<W>()
    }

    #[inline]
    fn publish<const PINS: usize>(&mut self) -> Result<(), Fault> {
        debug_assert!(self.write_len <= PINS);
        // All indices and increments were checked before publication.
        let writes = &self.scratch.writes[..self.write_len];
        let pins = self
            .layout
            .destinations::<PINS, _>(&self.store.cells, writes)?;
        let cell = pins.lookup();
        for (i, write) in writes.iter().enumerate() {
            atomic::store::<H>(&cell(i, write.slot).value, write.value);
        }
        for (i, write) in writes.iter().enumerate() {
            version::store::<H>(&cell(i, write.slot).version, write.old + 2);
        }
        self.acquired = 0;
        Ok(())
    }

    // For short logs the extra comparison can cost more than a scan.
    #[cfg(feature = "ss-ordered")]
    const TRACK_MAX: bool = (!L::SEGMENTED || cfg!(feature = "ss-pair-ro")) && W >= 16;

    #[inline]
    fn may_have_write(&self, slot: usize) -> bool {
        #[cfg(feature = "ss-ordered")]
        if Self::TRACK_MAX {
            return slot <= self.max_write_slot;
        }
        let _ = slot;
        true
    }

    fn write_cell<const POSITION: bool>(
        &mut self,
        slot: usize,
        value: u32,
        position: usize,
    ) -> Result<(), Fault> {
        self.layout.get(&self.store.cells, slot)?;
        self.scratch.counts.call(|d| &mut d.pending);
        if self.may_have_write(slot)
            && let Some(write) = self.scratch.writes[..self.write_len].iter_mut().find(|w| {
                self.scratch.counts.entry(|d| &mut d.pending);
                w.slot == slot
            })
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
        self.scratch.counts.call(|d| &mut d.link);
        let read = if self.seen & bit == 0 {
            usize::MAX
        } else if POSITION
            && position < self.read_len
            && self.scratch.reads.get(position).is_some_and(|r| {
                self.scratch.counts.entry(|d| &mut d.link);
                r.slot == slot
            })
        {
            position
        } else {
            self.scratch.reads[..self.read_len]
                .iter()
                .position(|r| {
                    self.scratch.counts.entry(|d| &mut d.link);
                    r.slot == slot
                })
                .unwrap_or(usize::MAX)
        };
        *write = Write {
            slot,
            value,
            read,
            old: 0,
        };
        #[cfg(feature = "ss-ordered")]
        if Self::TRACK_MAX {
            self.max_write_slot = self.max_write_slot.max(slot);
        }
        self.write_len += 1;
        Ok(())
    }

    #[cfg(feature = "ss-pair-ro")]
    #[cold]
    #[inline(never)]
    fn write_after_hint_miss(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.write(slot, value)
    }

    #[cfg(feature = "ss-pair-ro")]
    #[cold]
    #[inline(never)]
    fn read_after_hint_miss(&mut self, slot: usize) -> Result<u32, Fault> {
        self.read(slot)
    }

    #[cfg(feature = "ss-pair-ro")]
    // No pending writes or hints. The slot is absent from the active prefix,
    // which can contain one observation made by the segment owner.
    #[inline]
    fn read_first<const PRIOR: usize>(&mut self, slot: usize) -> Result<u32, Fault> {
        #[cfg(test)]
        {
            self.used_first = true;
        }
        let cell = self.layout.get(&self.store.cells, slot)?;
        self.scratch.counts.call(|d| &mut d.pending);
        self.scratch.counts.call(|d| &mut d.slot);
        self.scratch.counts.slot_result(false, false);
        if PRIOR >= R {
            return Err(Fault::ReadFull);
        }

        // Consuming hints via pending writes can leave next nonzero after
        // branch restoration. A fresh sample drops the tail, not the cursor.
        self.end = 0;
        let version = version::load::<H>(&cell.version);
        if PRIOR == 0 {
            self.scratch.counts.validation();
            self.scratch.counts.call(validation(ConflictReason::Read));
        } else {
            Self::validate::<true>(&self.layout, self.store, self.scratch, PRIOR)?;
        }
        let value = atomic::candidate::<H>(slot, &cell.value);
        if version & LOCKED != 0 || version::load::<H>(&cell.version) != version {
            self.scratch.conflict = slot;
            return Err(Fault::Conflict(ConflictReason::Read));
        }
        self.scratch.reads[PRIOR] = Observation {
            slot,
            version,
            locked: false,
        };
        self.scratch.counts.count(|d| &mut d.single_reads);
        self.scratch.counts.count(|d| &mut d.read_registrations);
        self.read_len = PRIOR + 1;
        let bit = 1u64.wrapping_shl(slot as u32);
        self.seen = if PRIOR == 0 { bit } else { self.seen | bit };
        Ok(value)
    }

    #[inline]
    fn read_cell<const POSITION: bool>(
        &mut self,
        slot: usize,
        position: usize,
        last: &mut usize,
    ) -> Result<u32, Fault> {
        *last = usize::MAX;
        let cell = self.layout.get(&self.store.cells, slot)?;
        let hinted = self.next < self.end && self.scratch.reads[self.next].slot == slot;
        self.scratch.counts.call(|d| &mut d.pending);
        if self.may_have_write(slot)
            && let Some(write) = self.scratch.writes[..self.write_len].iter().find(|w| {
                self.scratch.counts.entry(|d| &mut d.pending);
                w.slot == slot
            })
        {
            self.next += usize::from(hinted);
            return Ok(write.value);
        }
        // A clear bit proves absence. On a collision check the actual slot.
        let bit = 1u64.wrapping_shl(slot as u32);
        self.scratch.counts.call(|d| &mut d.slot);
        let positive = self.seen & bit != 0;
        // Only the active prefix contains observations. Prefetch entries
        // and stale entries from previous attempts must never match.
        let mut reuse = cfg!(feature = "ss-pair-ro");
        let prior = if POSITION
            && position < self.read_len
            && let Some(read) = self.scratch.reads.get(position).filter(|r| {
                self.scratch.counts.entry(|d| &mut d.slot);
                r.slot == slot
            }) {
            self.scratch.counts.event(|d| &mut d.position_hits);
            reuse = true;
            Some((position, read))
        } else if positive {
            self.scratch.reads[..self.read_len]
                .iter()
                .enumerate()
                .find(|(_, r)| {
                    self.scratch.counts.entry(|d| &mut d.slot);
                    r.slot == slot
                })
        } else {
            None
        };
        let repeated = prior.is_some();
        let actual = prior.map_or(self.read_len, |(index, _)| index);
        self.scratch.counts.slot_result(repeated, positive);
        if self.read_len == R && !repeated {
            return Err(Fault::ReadFull);
        }
        let version = if hinted {
            self.scratch.reads[self.next].version
        } else if let Some((_, prior)) = prior
            && reuse
        {
            // No snapshot extension: the original version spans the earlier
            // common point and must still match after loading the value.
            // A mismatched prefetch invalidates the entire remaining tail.
            self.end = 0;
            self.scratch.counts.event(|d| &mut d.rereads);
            prior.version
        } else {
            // Even reads with pending writes must span this new version load.
            self.end = 0;
            let version = version::load::<H>(&cell.version);
            Self::validate::<true>(&self.layout, self.store, self.scratch, self.read_len)?;
            version
        };
        let value = atomic::candidate::<H>(slot, &cell.value);
        if version & LOCKED != 0 || version::load::<H>(&cell.version) != version {
            self.scratch.conflict = slot;
            return Err(Fault::Conflict(ConflictReason::Read));
        }
        if D::ENABLED && hinted {
            self.scratch.counts.event(|d| &mut d.prefetched);
        }
        // The cursor advances even on a miss. Only the actual observation
        // can predict a later write's position in the retained prefix.
        if POSITION && cfg!(feature = "ss-ordered") {
            *last = actual;
        }
        if !repeated {
            if !hinted || self.read_len != self.next {
                self.scratch.reads[self.read_len] = Observation {
                    slot,
                    version,
                    locked: false,
                };
            }
            self.scratch.counts.count(|d| &mut d.read_registrations);
            self.read_len += 1;
            self.seen |= bit;
        }
        self.next += usize::from(hinted);
        Ok(value)
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    P,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Drop for Tx<'_, N, R, W, H, P, D, L, G>
{
    fn drop(&mut self) {
        self.rollback();
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    P,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Attempt for Tx<'_, N, R, W, H, P, D, L, G>
{
    fn prefetch_reads(&mut self, slots: &[usize]) {
        if self.read_len != 0 {
            return;
        }
        self.next = 0;
        self.end = 0;
        for &slot in slots.iter().take(R) {
            if let Ok(cell) = self.layout.get(&self.store.cells, slot) {
                self.scratch.reads[self.end] = Observation {
                    slot,
                    version: version::load::<H>(&cell.version),
                    locked: false,
                };
                if self.end == 0 {
                    self.scratch.counts.count(|d| &mut d.prefetches);
                }
                self.scratch.counts.count(|d| &mut d.prefetched_words);
                self.end += 1;
            }
        }
    }

    #[inline]
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.read_cell::<false>(slot, 0, &mut 0)
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline(always)]
    fn read_single(&mut self, slot: usize) -> Result<u32, Fault> {
        self.scratch.counts.count(|d| &mut d.single_read_hints);
        if self.write_len == 0 && self.next >= self.end {
            if self.read_len == 0 {
                return self.read_first::<0>(slot);
            }
            // A segment owner commonly reads the table generation first.
            // Keep and validate any such read, and resolve aliases and
            // membership-mask collisions through the ordinary path.
            if L::SEGMENTED && self.read_len == 1 && self.seen & 1u64.wrapping_shl(slot as u32) == 0
            {
                return self.read_first::<1>(slot);
            }
        }
        self.read_after_hint_miss(slot)
    }

    #[cfg(feature = "ss-position")]
    #[inline]
    fn read_prefix_len(&self) -> usize {
        self.read_len
    }

    #[cfg(feature = "ss-position")]
    #[inline]
    fn read_revisit_next(&mut self, slot: usize, cursor: &mut usize) -> Result<u32, Fault> {
        self.read_revisit_at(slot, cursor, &mut 0)
    }

    #[cfg(feature = "ss-position")]
    #[inline]
    fn read_revisit_at(
        &mut self,
        slot: usize,
        cursor: &mut usize,
        last: &mut usize,
    ) -> Result<u32, Fault> {
        let position = *cursor;
        *cursor = position.saturating_add(1);
        if L::SEGMENTED && !cfg!(feature = "ss-pair-ro") {
            *last = usize::MAX;
            return self.read(slot);
        }
        self.read_cell::<true>(slot, position, last)
    }

    #[inline]
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.write_cell::<false>(slot, value, 0)
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline(always)]
    fn write_after_single(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.scratch.counts.count(|d| &mut d.single_write_hints);
        if self.write_len != 0 || (!L::SEGMENTED && slot >= N) || W == 0 {
            return self.write_after_hint_miss(slot, value);
        }
        let read = match self.read_len {
            1 => 0,
            2 if L::SEGMENTED => 1,
            _ => return self.write_after_hint_miss(slot, value),
        };
        // Count the checked hint even if write_cell has to search again.
        // An exact active observation also proves accessibility: the
        // segment guard keeps that logical slot pinned through cleanup.
        self.scratch.counts.entry(|d| &mut d.link);
        if self.scratch.reads[read].slot != slot {
            return self.write_after_hint_miss(slot, value);
        }
        self.scratch.counts.call(|d| &mut d.pending);
        self.scratch.counts.call(|d| &mut d.link);
        self.scratch.writes[0] = Write {
            slot,
            value,
            read,
            old: 0,
        };
        if Self::TRACK_MAX {
            self.max_write_slot = slot;
        }
        self.scratch.counts.count(|d| &mut d.single_writes);
        self.write_len = 1;
        #[cfg(test)]
        {
            self.used_pair = true;
        }
        Ok(())
    }

    #[cfg(feature = "ss-ordered")]
    #[inline]
    fn write_revisit(&mut self, slot: usize, value: u32, position: usize) -> Result<(), Fault> {
        if L::SEGMENTED && !cfg!(feature = "ss-pair-ro") {
            return self.write(slot, value);
        }
        self.write_cell::<true>(slot, value, position)
    }

    fn commit(mut self) -> Result<(), Fault> {
        if self.write_len == 0 {
            return Ok(());
        }
        if let Err(fault) = self.prepare() {
            self.rollback();
            return Err(fault);
        }
        #[cfg(feature = "ss-pair-ro")]
        if L::SEGMENTED && W > 1 {
            return if self.write_len == 1 {
                self.publish::<1>()
            } else {
                self.publish_many()
            };
        }
        self.publish::<W>()
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline(always)]
    fn commit_read_only(self) -> Result<(), Fault> {
        if self.write_len == 0 {
            self.scratch.counts.count(|d| &mut d.read_only);
            return Ok(());
        }
        self.commit()
    }

    fn abort(mut self) {
        self.rollback();
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    P,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> AttemptAccess for Tx<'_, N, R, W, H, P, D, L, G>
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

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    P,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> AttemptLog for Tx<'_, N, R, W, H, P, D, L, G>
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

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    P,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> BranchWrites for Tx<'_, N, R, W, H, P, D, L, G>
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
        #[cfg(feature = "ss-ordered")]
        if Self::TRACK_MAX {
            self.max_write_slot = 0;
        }
        for (write, &value) in self.scratch.writes.iter_mut().zip(saved) {
            write.value = value;
            #[cfg(feature = "ss-ordered")]
            if Self::TRACK_MAX {
                self.max_write_slot = self.max_write_slot.max(write.slot);
            }
        }
        self.write_len = saved.len();
        true
    }
}

#[cfg(test)]
#[path = "ss_stm/tests.rs"]
mod tests;
