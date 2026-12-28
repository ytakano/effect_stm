//! Successful hinted reads span the end of the prefetch pass. To extend
//! that snapshot, sample a new version first, then validate every old read.
//! A successful update serializes at the start of final validation. Every
//! overlap matched at CAS and all remaining observations still match.

use super::version::{self, AtomicVersion, Version};
use crate::atomic::{self, Native, Observer};
use crate::diagnostics::ss::{Counts, Diagnostics, validation};
use crate::layout::{Destinations, Layout, Segments, Slot};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
#[cfg(feature = "ss-loop-prefetch")]
use stm_spi::LoopRead;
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
> {
    layout: L,
    hook: PhantomData<H>,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, P, D>,
    read_len: usize,
    write_len: usize,
    // Zero for the empty prefix. A matching bound still requires a lookup.
    #[cfg(feature = "ss-ordered")]
    max_write_slot: usize,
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
    const PREFETCH_LOOPS: bool = crate::SS_LOOP_PREFETCH;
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
> Tx<'a, N, R, W, H, P, D, L>
{
    fn begin(store: &'a Store<N>, scratch: &'a mut Scratch<R, W, P, D>, layout: L) -> Self {
        scratch.conflict = usize::MAX;
        Self {
            layout,
            hook: PhantomData,
            store,
            scratch,
            read_len: 0,
            write_len: 0,
            #[cfg(feature = "ss-ordered")]
            max_write_slot: 0,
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
> Tx<'_, N, R, W, H, P, D, L>
{
    fn prepare(&mut self) -> Result<(), Fault> {
        let limit = Version::MAX - 1;
        #[cfg(any(test, feature = "test-hooks"))]
        let limit = version::limit::<H>(limit);
        let writes = &mut self.scratch.writes[..self.write_len];
        writes.sort_unstable_by_key(|write| write.slot);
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
        Self::validate(
            &self.layout,
            self.store,
            self.scratch,
            self.read_len,
            ConflictReason::Validation,
        )
    }

    fn validate(
        layout: &L,
        store: &Store<N>,
        scratch: &mut Scratch<R, W, P, D>,
        read_len: usize,
        reason: ConflictReason,
    ) -> Result<(), Fault> {
        scratch.counts.validation();
        scratch.counts.call(validation(reason));
        for read in &scratch.reads[..read_len] {
            scratch.counts.entry(validation(reason));
            if !read.locked
                && version::load::<H>(&layout.get(&store.cells, read.slot)?.version) != read.version
            {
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

    #[cfg(feature = "ss-loop-prefetch")]
    fn predict_slot(
        &mut self,
        iteration: u32,
        row_start: usize,
        lanes: &[LoopRead],
        lane: LoopRead,
    ) -> Option<usize> {
        let (base, len, index) = match lane {
            LoopRead::Direct {
                base,
                len,
                start,
                stride,
            } => (
                base,
                len,
                start.checked_add(stride.checked_mul(iteration)?)?,
            ),
            LoopRead::Indirect {
                base,
                len,
                source,
                mask,
            } => {
                if !matches!(lanes.get(source), Some(LoopRead::Direct { .. })) {
                    return None;
                }
                // The current row holds only earlier, successfully prepared lanes.
                // Use the tentative value only for address prediction. The body
                // will still load and validate the source before using its value.
                let read = self.scratch.reads[row_start..self.end].get(source)?;
                let cell = self.store.cells.get(read.slot)?;
                let value = atomic::load::<H>(&cell.value);
                self.scratch.counts.event(|d| &mut d.predictions);
                (base, len, value & mask)
            }
        };
        let index = usize::try_from(index).ok()?;
        if index >= len {
            return None;
        }
        base.checked_add(index)
    }

    // Keep early returns inside this helper. A partial batch needs the
    // same validation as a full batch when extending an existing snapshot.
    #[cfg(feature = "ss-loop-prefetch")]
    fn prepare_loop_range(&mut self, iterations: core::ops::Range<u32>, lanes: &[LoopRead]) {
        for iteration in iterations {
            let row_start = self.end;
            for &lane in lanes {
                if self.end == R {
                    return;
                }
                let Some(slot) = self.predict_slot(iteration, row_start, lanes, lane) else {
                    return;
                };
                let Some(cell) = self.store.cells.get(slot) else {
                    return;
                };
                let version = version::load::<H>(&cell.version);
                if version & LOCKED != 0 {
                    return;
                }
                self.scratch.reads[self.end] = Observation {
                    slot,
                    version,
                    locked: false,
                };
                self.end += 1;
                self.scratch.counts.event(|d| &mut d.loop_prepared);
            }
        }
    }

    // For short logs the extra comparison can cost more than a scan.
    #[cfg(feature = "ss-ordered")]
    const TRACK_MAX: bool = W >= 16;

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

    // Specialize at the call site so ordinary reads need no runtime policy check.
    #[inline]
    fn read_cell<const REREAD: bool, const POSITION: bool>(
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
        let mut reuse = REREAD;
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
        } else if reuse && let Some((_, prior)) = prior {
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
            Self::validate(
                &self.layout,
                self.store,
                self.scratch,
                self.read_len,
                ConflictReason::Read,
            )?;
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
        if POSITION && crate::SS_ORDERED {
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
> Drop for Tx<'_, N, R, W, H, P, D, L>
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
> Attempt for Tx<'_, N, R, W, H, P, D, L>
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
                self.end += 1;
            }
        }
    }

    #[cfg(feature = "ss-loop-prefetch")]
    fn prefetch_loop(&mut self, iterations: core::ops::Range<u32>, lanes: &[LoopRead]) {
        if L::SEGMENTED
            || self.write_len != 0
            || self.next < self.end
            || lanes.is_empty()
            || iterations.is_empty()
        {
            return;
        }
        if iterations.start == 0 {
            if self.read_len != 0 {
                return;
            }
            self.next = 0;
            self.end = 0;
        } else {
            let offset = usize::try_from(iterations.start)
                .ok()
                .and_then(|start| start.checked_mul(lanes.len()));
            if self.read_len == 0
                || self.read_len > self.next
                || self.next != self.end
                || offset != Some(self.next)
            {
                return;
            }
        }

        self.prepare_loop_range(iterations, lanes);
        if self.read_len != 0 && self.end > self.next {
            // Every successful new read must span the end of this batch.
            // Recheck the old observations after sampling all new versions.
            let conflict = self.scratch.conflict;
            self.scratch.counts.event(|d| &mut d.loop_extensions);
            if Self::validate(
                &self.layout,
                self.store,
                self.scratch,
                self.read_len,
                ConflictReason::Read,
            )
            .is_err()
            {
                // A speculative failure must not decide the body's outcome.
                self.scratch.conflict = conflict;
                self.end = self.next;
            }
        }
    }

    #[inline]
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.read_cell::<{ crate::SS_REREAD }, false>(slot, 0, &mut 0)
    }

    #[inline]
    fn read_revisit(&mut self, slot: usize) -> Result<u32, Fault> {
        self.read_cell::<{ crate::SS_REREAD || crate::SS_SELECTIVE }, false>(slot, 0, &mut 0)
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
        self.read_cell::<{ crate::SS_REREAD || crate::SS_SELECTIVE }, true>(slot, position, last)
    }

    #[inline]
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.write_cell::<false>(slot, value, 0)
    }

    #[cfg(feature = "ss-ordered")]
    #[inline]
    fn write_revisit(&mut self, slot: usize, value: u32, position: usize) -> Result<(), Fault> {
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
        // All indices and increments were checked before publication.
        let writes = &self.scratch.writes[..self.write_len];
        let pins = self
            .layout
            .destinations::<W, _>(&self.store.cells, writes)?;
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
> AttemptAccess for Tx<'_, N, R, W, H, P, D, L>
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
> AttemptLog for Tx<'_, N, R, W, H, P, D, L>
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
> BranchWrites for Tx<'_, N, R, W, H, P, D, L>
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
