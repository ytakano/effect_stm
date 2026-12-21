//! Bounded TL2. A stable unlocked version no newer than the begin clock
//! belongs to that snapshot: later reservations have larger versions, and
//! all write locks precede reservation. A failed reservation or validation
//! publishes nothing. Successful updates serialize at reservation, once
//! every original observation is confirmed to hold there.

use crate::layout::{Destinations, Layout, Segments};
use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{Counts, Diagnostics},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Fault, Log, Read, Rebase, RebaseError};
use stm_spi::{SegmentGuard, SegmentedBackend, SegmentedRebase};

const LOCKED: u32 = 1;
const MAX_VERSION: u32 = u32::MAX >> 1;

/// One strong CAS per available write lock and one per clock reservation.
/// A busy lock, a lost CAS or a failed check ends the attempt immediately.
pub type Tl2 = Bounded<Native, ()>;

/// Diagnostic variant. Counts all CAS attempts, post-reservation validation
/// passes, and entries examined in log lookups and read-set validation
/// (including ownership searches). Sorting and fixed store/release passes
/// are excluded. Counts saturate at u64::MAX and reset on take_counters.
pub type Tl2WithCounters = Bounded<Native, Counts>;

pub struct Bounded<H, D>(PhantomData<(H, D)>);

pub struct Cell {
    value: AtomicU32,
    // Encoded as (version << 1) | locked.
    lock: AtomicU32,
}

pub struct Store<const N: usize> {
    clock: AtomicU32,
    cells: [Cell; N],
}

impl Tl2 {
    /// Byte offsets of the value and its versioned lock from the store base.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            let base = core::mem::offset_of!(Store<N>, cells) + slot * size_of::<Cell>();
            (
                base + core::mem::offset_of!(Cell, value),
                Some(base + core::mem::offset_of!(Cell, lock)),
            )
        })
    }
}

pub struct Scratch<const R: usize, const W: usize, D> {
    // Both sets save the original unlocked word, not the raw clock.
    log: Log<R, W, u32, u32>,
    counts: D,
}

pub struct Tx<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D,
    L: Layout<Cell> = (),
> {
    layout: L,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, D>,
    rv: u32,
    acquired: usize,
    hook: PhantomData<H>,
}

impl<H: Observer, D: Diagnostics> Backend for Bounded<H, D> {
    const ID: &'static str = if D::ENABLED {
        "tl2-bounded-diagnostic"
    } else {
        "tl2-bounded"
    };
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            clock: AtomicU32::new(0),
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

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::FixedFixture for Bounded<H, D> {
    type Instrumented<T: Observer> = Bounded<T, D>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N> {
        <Self as crate::model::SegmentFixture>::near_limit(initial)
    }
}

impl<H: Observer, D: Diagnostics> Rebase for Bounded<H, D> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        Self::check_segment(&store.cells, false)?;
        // All old snapshots are gone. Reset every lock word so even a
        // reader starting at clock zero can read every committed value.
        atomic::reset(&store.clock, 0);
        Self::reset_segment(&mut store.cells);
        Ok(())
    }
}

impl<H: Observer, D: Diagnostics> SegmentedRebase for Bounded<H, D> {
    fn fixed_word<const N: usize>(store: &mut Store<N>, slot: usize) -> Option<u32> {
        Some(atomic::load::<Native>(&store.cells.get(slot)?.value))
    }

    fn check_segment(cells: &[Cell], prepared: bool) -> Result<(), RebaseError> {
        for cell in cells {
            let word = atomic::load::<Native>(&cell.lock);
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
            atomic::reset(&cell.lock, 0);
        }
    }
}

/// A fresh fixture with two reservations left for host conformance tests.
#[cfg(feature = "test-hooks")]
pub fn tl2_near_exhaustion<const N: usize>(initial: [u32; N]) -> Store<N> {
    Store {
        clock: AtomicU32::new(MAX_VERSION - 2),
        cells: initial.map(Tl2::init_cell),
    }
}

/// A new orphaned lock for negative owner-side maintenance tests.
#[cfg(feature = "test-hooks")]
pub fn tl2_locked_cell(value: u32) -> Cell {
    Cell {
        value: AtomicU32::new(value),
        lock: AtomicU32::new(LOCKED),
    }
}

/// A new fixed prefix with a nonzero clock and its last cell locked.
#[cfg(feature = "test-hooks")]
pub fn tl2_locked_prefix<const N: usize>(initial: [u32; N]) -> Store<N> {
    Store {
        clock: AtomicU32::new(1),
        cells: core::array::from_fn(|i| Cell {
            value: AtomicU32::new(initial[i]),
            lock: AtomicU32::new(2 | u32::from(i + 1 == N)),
        }),
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::SegmentFixture for Bounded<H, D> {
    fn near_limit<const N: usize>(initial: [u32; N]) -> Store<N> {
        tl2_near_exhaustion(initial)
    }

    fn fixed_image<const N: usize>(store: &Store<N>) -> (u32, [(u32, u32); N]) {
        (
            atomic::load::<Native>(&store.clock),
            store.cells.each_ref().map(Self::cell_image),
        )
    }

    fn cell_image(cell: &Cell) -> (u32, u32) {
        (
            atomic::load::<Native>(&cell.value),
            atomic::load::<Native>(&cell.lock),
        )
    }
}

impl<H: Observer, D: Diagnostics> SegmentedBackend for Bounded<H, D> {
    type Cell = Cell;
    fn init_cell(value: u32) -> Cell {
        Cell {
            value: AtomicU32::new(value),
            lock: AtomicU32::new(0),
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

impl<'a, const N: usize, const R: usize, const W: usize, H: Observer, D, L: Layout<Cell>>
    Tx<'a, N, R, W, H, D, L>
{
    fn begin(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        layout: L,
    ) -> Result<Self, Fault> {
        // A forgotten SPI guard may have left entries for another store.
        scratch.log.reset();
        Ok(Tx {
            layout,
            store,
            scratch,
            rv: atomic::load::<H>(&store.clock),
            acquired: 0,
            hook: PhantomData,
        })
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D, L: Layout<Cell>>
    Tx<'_, N, R, W, H, D, L>
{
    fn rollback(&mut self) {
        for entry in self.scratch.log.writes().iter().take(self.acquired) {
            atomic::store::<H>(
                &self
                    .layout
                    .get(&self.store.cells, entry.slot)
                    .expect("acquired lock remains pinned")
                    .lock,
                entry.metadata,
            );
        }
        self.acquired = 0;
        self.scratch.log.reset();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D, L: Layout<Cell>> Drop
    for Tx<'_, N, R, W, H, D, L>
{
    fn drop(&mut self) {
        self.rollback();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D: Diagnostics, L: Layout<Cell>>
    Tx<'_, N, R, W, H, D, L>
{
    fn prepare(&mut self, limit: u32) -> Result<u32, Fault> {
        let Scratch { log, counts } = &mut *self.scratch;
        for (slot, saved) in log.sorted_write_metadata() {
            let lock = &self.layout.get(&self.store.cells, slot)?.lock;
            let old = atomic::load::<H>(lock);
            if old & LOCKED != 0 {
                return Err(Fault::Conflict(ConflictReason::WriteLock));
            }
            counts.cas();
            atomic::cas::<H>(lock, old, old | LOCKED)
                .map_err(|_| Fault::Conflict(ConflictReason::WriteLock))?;
            *saved = old;
            self.acquired += 1;
        }

        // The clock is unencoded. Even a later validation failure consumes
        // this reservation, preventing reuse of a snapshot timestamp.
        let clock = &self.store.clock;
        let current = atomic::load::<H>(clock);
        if current >= limit {
            return Err(Fault::VersionExhausted);
        }
        let wv = current + 1;
        counts.cas();
        atomic::cas::<H>(clock, current, wv)
            .map_err(|_| Fault::Conflict(ConflictReason::ClockReservation))?;

        counts.validation();
        for read in log.reads() {
            counts.scan();
            let word = atomic::load::<H>(&self.layout.get(&self.store.cells, read.slot)?.lock);
            let valid = if word & LOCKED == 0 {
                word == read.metadata
            } else {
                // All writes are now locked. Only our own locks can be
                // validated against the version saved just before the CAS.
                let writes = log.writes();
                writes
                    .binary_search_by_key(&read.slot, |entry| {
                        counts.scan();
                        entry.slot
                    })
                    .is_ok_and(|index| writes[index].metadata == read.metadata)
            };
            if !valid {
                return Err(Fault::Conflict(ConflictReason::Validation));
            }
        }
        Ok(wv << 1)
    }

    fn commit_with_limit(mut self, limit: u32) -> Result<(), Fault> {
        if self.scratch.log.writes().is_empty() {
            self.scratch.log.reset();
            return Ok(());
        }
        if let Err(fault) = self
            .prepare(limit)
            .and_then(|version| self.publish(version))
        {
            self.rollback();
            return Err(fault);
        }
        self.acquired = 0;
        self.scratch.log.reset();
        Ok(())
    }

    fn publish(&self, version: u32) -> Result<(), Fault> {
        // The log stays in lock order throughout both publication passes.
        let writes = self.scratch.log.writes();
        let pins = self
            .layout
            .destinations::<W, _>(&self.store.cells, writes)?;
        let cell = pins.lookup();
        for (i, entry) in writes.iter().enumerate() {
            atomic::store::<H>(&cell(i, entry.slot).value, entry.value);
        }
        for (i, entry) in writes.iter().enumerate() {
            atomic::store::<H>(&cell(i, entry.slot).lock, version);
        }
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D: Diagnostics, L: Layout<Cell>>
    Attempt for Tx<'_, N, R, W, H, D, L>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.layout.get(&self.store.cells, slot)?;
        let Scratch { log, counts } = &mut *self.scratch;
        match log.read_with_scan(slot, || counts.scan())? {
            Read::Pending(value) => Ok(value),
            Read::Shared(observation) => {
                let before = atomic::load::<H>(&cell.lock);
                let value = atomic::candidate::<H>(slot, &cell.value);
                let after = atomic::load::<H>(&cell.lock);
                if before != after || before & LOCKED != 0 || (before >> 1) > self.rv {
                    return Err(Fault::Conflict(ConflictReason::Read));
                }
                observation.record(value, before)
            }
        }
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.layout.get(&self.store.cells, slot)?;
        let Scratch { log, counts } = &mut *self.scratch;
        log.write_with_scan(slot, value, 0, || counts.scan())
    }

    fn commit(self) -> Result<(), Fault> {
        let limit = MAX_VERSION;
        #[cfg(any(test, feature = "test-hooks"))]
        let limit = limit.min(H::COUNTER_LIMIT.try_into().unwrap_or(limit));
        self.commit_with_limit(limit)
    }

    fn abort(mut self) {
        self.rollback();
    }
}

#[cfg(test)]
mod tests;
