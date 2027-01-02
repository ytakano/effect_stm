//! Bounded Multiverse. Every attempt reads at its initial even sequence.
//! After a conflict this worker registers that snapshot on the next attempt,
//! letting updaters conservatively save intervals for sampled reader stamps,
//! including unconfirmed registrations and readers that have since left.
//! This replaces global mode transitions, linked lists and background GC.
//! Versioned execution ends at the first write. Updates must still acquire
//! the original sequence and serialize at the next even publication.

use super::version::{self, AtomicVersion, Version};
use crate::controlled::{Controllable, Held, Region};
use crate::layout::{Destinations, Layout, Segments};
use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{Counts, Diagnostics},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Fault, Log, Read, Rebase, RebaseError};
use stm_spi::{SegmentGuard, SegmentedBackend, SegmentedRebase};

const START: Version = 2;
const READERS: usize = 8;
const HISTORY: usize = 2;

/// One strong CAS per registration slot and one per updating commit.
pub type Multiverse = Bounded<Native, ()>;

/// Counts strong CAS attempts, snapshot checks (registration, shared
/// reads and transition to writing), and scans of logs, registrations,
/// copied reader stamps and history entries.
pub type MultiverseWithCounters = Bounded<Native, Counts>;

pub struct Bounded<H, D>(PhantomData<(H, D)>);

pub struct Store<const N: usize> {
    seq: AtomicVersion,
    readers: [AtomicVersion; READERS],
    cells: [Cell; N],
}

#[repr(C)]
pub struct Cell {
    value: AtomicU32,
    from: AtomicVersion,
    history: [HistoryEntry; HISTORY],
}

#[repr(C)]
#[derive(Default)]
struct HistoryEntry {
    from: AtomicVersion,
    until: AtomicVersion,
    value: AtomicU32,
}

impl Multiverse {
    /// First and last accessed words of this cell, excluding trailing padding.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            let base = core::mem::offset_of!(Store<N>, cells) + slot * size_of::<Cell>();
            (
                base,
                Some(
                    base + core::mem::offset_of!(Cell, history)
                        + (HISTORY - 1) * size_of::<HistoryEntry>()
                        + core::mem::offset_of!(HistoryEntry, value),
                ),
            )
        })
    }
}

// A zero start means this write needs no history entry.
#[derive(Clone, Copy, Default)]
struct Save {
    index: usize,
    from: Version,
    value: u32,
}

pub struct Scratch<const R: usize, const W: usize, D> {
    log: Log<R, W, (), Save>,
    counts: D,
    versioned_next: bool,
}

pub struct Tx<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D,
    L: Layout<Cell> = (),
    G: Region = (),
> {
    control: G,
    layout: L,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, D>,
    start: Version,
    registration: Option<&'a AtomicVersion>,
    owns_sequence: bool,
    hook: PhantomData<H>,
}

impl<H: Observer, D: Diagnostics> Backend for Bounded<H, D> {
    const ID: &'static str = backend_id!("multiverse-bounded", Version, D::ENABLED);
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            seq: AtomicVersion::new(START),
            readers: Default::default(),
            cells: initial.map(Self::init_cell),
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(Self::into_value)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W, D> {
        Scratch {
            log: Log::new(),
            counts: D::default(),
            versioned_next: false,
        }
    }

    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Scratch<R, W, D>,
    ) -> Option<Counters> {
        scratch.counts.take()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        Tx::begin(store, scratch, ())
    }
}

impl<C: stm_spi::LocalControl, H: Observer, D: Diagnostics> Controllable<C> for Bounded<H, D> {
    type ControlledTx<'a, const N: usize, const R: usize, const W: usize> =
        Tx<'a, N, R, W, H, D, (), Held<C>>;

    fn begin_controlled<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::ControlledTx<'a, N, R, W>, Fault> {
        Tx::begin(store, scratch, ())
    }
}

impl<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Tx<'a, N, R, W, H, D, L, G>
{
    fn begin(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        layout: L,
    ) -> Result<Self, Fault> {
        scratch.log.reset();
        let start = version::load::<H>(&store.seq);
        let conflict = Fault::Conflict(ConflictReason::Begin);
        if start & 1 != 0 {
            scratch.versioned_next = true;
            return Err(conflict);
        }
        let mut registration = None;
        if scratch.versioned_next {
            let entry = store
                .readers
                .iter()
                .find(|entry| {
                    scratch.counts.scan();
                    scratch.counts.cas();
                    version::cas::<H>(entry, 0, start).is_ok()
                })
                .ok_or(conflict)?;
            // A writer may already have sampled this slot as empty.
            // Successful registration must precede that writer's CAS.
            scratch.counts.validation();
            if version::load::<H>(&store.seq) != start {
                version::store::<H>(entry, 0);
                return Err(conflict);
            }
            registration = Some(entry);
            scratch.versioned_next = false;
        }
        Ok(Tx {
            control: G::default(),
            layout,
            store,
            scratch,
            start,
            registration,
            owns_sequence: false,
            hook: PhantomData,
        })
    }
}

impl<H: Observer, D: Diagnostics> SegmentedBackend for Bounded<H, D> {
    type Cell = Cell;
    fn init_cell(value: u32) -> Cell {
        Cell {
            value: AtomicU32::new(value),
            from: AtomicVersion::new(START),
            history: Default::default(),
        }
    }
    fn into_value(cell: Cell) -> u32 {
        cell.value.into_inner()
    }

    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<Cell>> =
        Tx<'a, N, R, W, H, D, Segments<G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Cell>,
    >(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        Tx::begin(store, scratch, Segments(guard))
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::FixedFixture for Bounded<H, D> {
    type Instrumented<T: Observer> = Bounded<T, D>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N> {
        let store = Self::init(initial);
        version::reset(&store.seq, Version::MAX - 5);
        store
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::SegmentFixture for Bounded<H, D> {
    fn near_limit<const N: usize>(initial: [u32; N]) -> Store<N> {
        <Self as crate::model::FixedFixture>::near_boundary(initial)
    }

    fn fixed_image<const N: usize>(store: &Store<N>) -> (u64, [(u32, u64); N]) {
        (
            version::image(&store.seq),
            store.cells.each_ref().map(Self::cell_image),
        )
    }

    fn cell_image(cell: &Cell) -> (u32, u64) {
        (
            atomic::load::<Native>(&cell.value),
            version::image(&cell.from),
        )
    }
}

/// A fresh fixture left in the middle of an update.
#[cfg(feature = "test-hooks")]
pub fn multiverse_odd_prefix<const N: usize>(initial: [u32; N]) -> Store<N> {
    let store = Multiverse::init(initial);
    version::reset(&store.seq, START + 1);
    store
}

/// A new cell that fails the prepared segment check.
#[cfg(feature = "test-hooks")]
pub fn multiverse_used_cell(value: u32) -> Cell {
    let cell = Multiverse::init_cell(value);
    version::reset(&cell.from, START + 2);
    cell
}

impl<H: Observer, D: Diagnostics> Rebase for Bounded<H, D> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        if version::load::<Native>(&store.seq) & 1 != 0 {
            return Err(RebaseError::Locked);
        }
        for entry in &store.readers {
            if version::load::<Native>(entry) != 0 {
                return Err(RebaseError::Registered);
            }
        }

        // No pre-maintenance snapshot can resume. Exclude every old
        // interval before readers can register the same stamps again.
        version::reset(&store.seq, START);
        Self::reset_segment(&mut store.cells);
        Ok(())
    }
}

impl<H: Observer, D: Diagnostics> SegmentedRebase for Bounded<H, D> {
    fn fixed_word<const N: usize>(store: &mut Store<N>, slot: usize) -> Option<u32> {
        Some(atomic::load::<Native>(&store.cells.get(slot)?.value))
    }

    fn check_segment(cells: &[Cell], prepared: bool) -> Result<(), RebaseError> {
        // Published cells have no individual locks or registrations.
        if prepared {
            for cell in cells {
                if version::load::<Native>(&cell.from) != START
                    || cell.history.iter().any(|old| {
                        version::load::<Native>(&old.from) != 0
                            || version::load::<Native>(&old.until) != 0
                            || atomic::load::<Native>(&old.value) != 0
                    })
                {
                    return Err(RebaseError::Mismatch);
                }
            }
        }
        Ok(())
    }

    fn reset_segment(cells: &mut [Cell]) {
        for cell in cells {
            version::reset(&cell.from, START);
            for old in &cell.history {
                version::reset(&old.from, 0);
                version::reset(&old.until, 0);
                atomic::reset(&old.value, 0);
            }
        }
    }
}

impl Cell {
    fn version_at<H: Observer>(
        &self,
        start: Version,
        counts: &mut impl Diagnostics,
    ) -> Option<&AtomicU32> {
        if version::load::<H>(&self.from) <= start {
            return Some(&self.value);
        }
        self.history
            .iter()
            .find(|old| {
                counts.scan();
                let from = version::load::<H>(&old.from);
                from != 0 && from <= start && start < version::load::<H>(&old.until)
            })
            .map(|old| &old.value)
    }

    fn plan<H: Observer>(
        &self,
        readers: &[Version],
        counts: &mut impl Diagnostics,
    ) -> Result<Save, Fault> {
        fn protected(
            readers: &[Version],
            from: Version,
            until: Version,
            counts: &mut impl Diagnostics,
        ) -> bool {
            readers.iter().any(|&stamp| {
                counts.scan();
                from <= stamp && stamp < until
            })
        }
        let from = version::load::<H>(&self.from);
        if !protected(readers, from, Version::MAX, counts) {
            return Ok(Save::default());
        }
        for (index, old) in self.history.iter().enumerate() {
            counts.scan();
            let prior = version::load::<H>(&old.from);
            if prior == 0 || !protected(readers, prior, version::load::<H>(&old.until), counts) {
                return Ok(Save {
                    index,
                    from,
                    value: atomic::load::<H>(&self.value),
                });
            }
        }
        Err(Fault::Conflict(ConflictReason::WriteLock))
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D, L: Layout<Cell>, G: Region>
    Tx<'_, N, R, W, H, D, L, G>
{
    fn unregister(&mut self) {
        if let Some(entry) = self.registration.take() {
            version::store::<H>(entry, 0);
        }
    }

    fn cleanup(&mut self) {
        self.unregister();
        if self.owns_sequence {
            version::store::<H>(&self.store.seq, self.start);
            self.owns_sequence = false;
        }
        self.scratch.log.reset();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D, L: Layout<Cell>, G: Region>
    Drop for Tx<'_, N, R, W, H, D, L, G>
{
    fn drop(&mut self) {
        self.cleanup();
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Tx<'_, N, R, W, H, D, L, G>
{
    fn publish(&mut self) -> Result<(), Fault> {
        let Scratch { log, counts, .. } = &mut *self.scratch;
        if log.writes().is_empty() {
            return Ok(());
        }
        let next = self.start.checked_add(2).ok_or(Fault::VersionExhausted)?;
        #[cfg(any(test, feature = "test-hooks"))]
        if next > version::limit::<H>(Version::MAX) {
            return Err(Fault::VersionExhausted);
        }
        {
            let plans = log.sorted_write_metadata();
            counts.cas();
            self.control.enter();
            version::cas::<H>(&self.store.seq, self.start, self.start + 1)
                .map_err(|_| Fault::Conflict(ConflictReason::WriteLock))?;
            self.owns_sequence = true;

            // No new reader can confirm a registration while the sequence
            // is odd. A reader leaving during this scan can only cause an
            // unnecessary save. Protection of a live snapshot never lapses.
            let mut readers = [0; READERS];
            let mut len = 0;
            for entry in &self.store.readers {
                counts.scan();
                let stamp = version::load::<H>(entry);
                if stamp != 0 {
                    readers[len] = stamp;
                    len += 1;
                }
            }
            if len != 0 {
                for (slot, save) in plans {
                    let cell = self.layout.get(&self.store.cells, slot)?;
                    *save = cell.plan::<H>(&readers[..len], counts)?;
                }
            }
        }
        // No write (including an old value) until every destination
        // is known. Only write() and plan() supply indices below.
        let writes = log.writes();
        let pins = self
            .layout
            .destinations::<W, _>(&self.store.cells, writes)?;
        let destination = pins.lookup();
        for (i, write) in writes.iter().enumerate() {
            let cell = destination(i, write.slot);
            let save = write.metadata;
            if save.from != 0 {
                let old = &cell.history[save.index];
                version::store::<H>(&old.from, save.from);
                version::store::<H>(&old.until, next);
                atomic::store::<H>(&old.value, save.value);
            }
            atomic::store::<H>(&cell.value, write.value);
            version::store::<H>(&cell.from, next);
        }
        version::store::<H>(&self.store.seq, next);
        self.owns_sequence = false;
        Ok(())
    }
}

impl_log_access!(
    Tx<'_, N, R, W, H, D, L, G>,
    G: Region, H: Observer, D: Diagnostics, L: Layout<Cell>
);

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Attempt for Tx<'_, N, R, W, H, D, L, G>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.layout.get(&self.store.cells, slot)?;
        let Scratch {
            log,
            counts,
            versioned_next,
        } = &mut *self.scratch;
        let observation = match log.read_with_scan(slot, || counts.scan())? {
            Read::Pending(value) => return Ok(value),
            Read::Shared(observation) => observation,
        };
        counts.validation();
        let mut seq = self.start;
        let word = if self.registration.is_some() {
            seq = version::load::<H>(&self.store.seq);
            if seq & 1 != 0 {
                None
            } else {
                cell.version_at::<H>(self.start, counts)
            }
        } else {
            Some(&cell.value)
        };
        // Even a historical lookup can race with publication. A failed
        // writer restores the same sequence only if no cell was changed.
        let result = word
            .and_then(|word| {
                let value = atomic::candidate::<H>(slot, word);
                (version::load::<H>(&self.store.seq) == seq).then_some(value)
            })
            .ok_or(Fault::Conflict(ConflictReason::Read))
            .and_then(|value| observation.record(value, ()));
        *versioned_next = matches!(result, Err(Fault::Conflict(_)));
        result
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.layout.get(&self.store.cells, slot)?;
        let Scratch { log, counts, .. } = &mut *self.scratch;
        log.write_with_scan(slot, value, Save::default(), || counts.scan())?;
        if self.registration.is_some() {
            self.unregister();
            self.scratch.counts.validation();
            if version::load::<H>(&self.store.seq) != self.start {
                self.scratch.versioned_next = true;
                return Err(Fault::Conflict(ConflictReason::Validation));
            }
        }
        Ok(())
    }

    fn commit(mut self) -> Result<(), Fault> {
        let result = self.publish();
        self.scratch.versioned_next = matches!(result, Err(Fault::Conflict(_)));
        self.cleanup();
        result
    }

    fn abort(mut self) {
        self.cleanup();
    }
}

#[cfg(test)]
#[path = "multiverse/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "multiverse/segmented_tests.rs"]
mod segmented_tests;
