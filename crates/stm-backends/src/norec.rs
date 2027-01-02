//! Bounded NOrec. Each shared read belongs to the last confirmed even
//! sequence. Moving to a newer snapshot requires every earlier observation
//! to hold throughout a stable sequence, including reads later overwritten.
//! A read-only attempt can finish at its last snapshot. An update takes
//! exclusive ownership by changing that snapshot to odd and serializes at
//! publication of the next even sequence. Failed attempts own no resources.

use super::version::{self, AtomicVersion, Version};
use super::{NorecCell as Cell, norec_value};
use crate::controlled::{Controllable, Held, Region};
use crate::layout::{Destinations, Layout, Segments};
use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{Counts, Diagnostics},
};
use core::marker::PhantomData;
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Entry, Fault, Log, Read};
use stm_spi::{Rebase, RebaseError, SegmentGuard, SegmentedBackend, SegmentedRebase};

const MAX_SEQUENCE: Version = Version::MAX - 1;

/// At most one revalidation per shared read and one per updating commit.
/// Writers use at most two strong CAS operations and never wait.
pub type Norec = Bounded<Native, ()>;

/// Counts all CAS attempts, revalidation passes (including odd or changing
/// sequences), and entries examined in lookups and revalidation. A failed
/// start only loads the sequence and adds zero to each counter. Totals
/// saturate at u64::MAX and reset on take_counters.
pub type NorecWithCounters = Bounded<Native, Counts>;

pub struct Bounded<H, D>(PhantomData<(H, D)>);

pub struct Store<const N: usize> {
    seq: AtomicVersion,
    cells: [Cell; N],
}

impl Norec {
    /// Byte offset of the value. There is no per-cell lock.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            (
                core::mem::offset_of!(Store<N>, cells) + slot * size_of::<Cell>(),
                None,
            )
        })
    }
}

pub struct Scratch<const R: usize, const W: usize, D> {
    log: Log<R, W>,
    counts: D,
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H, D, L = (), G: Region = ()> {
    control: G,
    layout: L,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, D>,
    snapshot: Version,
    hook: PhantomData<H>,
}

impl<H: Observer, D: Diagnostics> Backend for Bounded<H, D> {
    const ID: &'static str = backend_id!("norec-bounded", Version, D::ENABLED);
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            seq: AtomicVersion::new(0),
            cells: initial.map(Cell::new),
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(Cell::into_inner)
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

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::FixedFixture for Bounded<H, D> {
    type Instrumented<T: Observer> = Bounded<T, D>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N> {
        <Self as crate::model::SegmentFixture>::near_limit(initial)
    }
}

impl<H: Observer, D: Diagnostics> Rebase for Bounded<H, D> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        // Exclusive access rules out changes between inspection and reset.
        if version::load::<Native>(&store.seq) & 1 != 0 {
            return Err(RebaseError::Locked);
        }
        version::reset(&store.seq, 0);
        Ok(())
    }
}

impl<H: Observer, D: Diagnostics> SegmentedRebase for Bounded<H, D> {
    fn fixed_word<const N: usize>(store: &mut Store<N>, slot: usize) -> Option<u32> {
        Some(atomic::load::<Native>(norec_value(store.cells.get(slot)?)))
    }

    // The one sequence in the fixed store covers every segment.
    fn check_segment(_: &[Cell], _: bool) -> Result<(), RebaseError> {
        Ok(())
    }

    fn reset_segment(_: &mut [Cell]) {}
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::SegmentFixture for Bounded<H, D> {
    fn near_limit<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            seq: AtomicVersion::new(MAX_SEQUENCE - 4),
            cells: initial.map(Cell::new),
        }
    }

    fn fixed_image<const N: usize>(store: &Store<N>) -> (u64, [(u32, u64); N]) {
        (
            version::image(&store.seq),
            store.cells.each_ref().map(Self::cell_image),
        )
    }

    fn cell_image(cell: &Cell) -> (u32, u64) {
        (atomic::load::<Native>(norec_value(cell)), 0)
    }
}

impl<H: Observer, D: Diagnostics> SegmentedBackend for Bounded<H, D> {
    type Cell = Cell;
    fn init_cell(value: u32) -> Cell {
        Cell::new(value)
    }
    fn into_value(cell: Cell) -> u32 {
        cell.into_inner()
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

impl<'a, const N: usize, const R: usize, const W: usize, H: Observer, D, L: Layout<Cell>, G: Region>
    Tx<'a, N, R, W, H, D, L, G>
{
    fn begin(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        layout: L,
    ) -> Result<Self, Fault> {
        // A forgotten SPI guard may have left entries for another store.
        scratch.log.reset();
        let snapshot = version::load::<H>(&store.seq);
        if snapshot & 1 != 0 {
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        Ok(Tx {
            control: G::default(),
            layout,
            store,
            scratch,
            snapshot,
            hook: PhantomData,
        })
    }
}

impl<const N: usize> Store<N> {
    fn revalidate<H: Observer>(
        &self,
        layout: &impl Layout<Cell>,
        reads: &[Entry<()>],
        counts: &mut impl Diagnostics,
    ) -> Result<Version, Fault> {
        let conflict = Fault::Conflict(ConflictReason::Validation);
        counts.validation();
        let seq = version::load::<H>(&self.seq);
        if seq & 1 != 0 {
            return Err(conflict);
        }
        for read in reads {
            counts.scan();
            let cell = layout.get(&self.cells, read.slot)?;
            if atomic::candidate::<H>(read.slot, norec_value(&cell)) != read.value {
                return Err(conflict);
            }
        }
        if version::load::<H>(&self.seq) != seq {
            return Err(conflict);
        }
        Ok(seq)
    }

    fn try_acquire<H: Observer>(
        &self,
        snapshot: Version,
        limit: Version,
        control: &mut impl Region,
        counts: &mut impl Diagnostics,
    ) -> Result<Option<Version>, Fault> {
        let next = snapshot
            .checked_add(2)
            .filter(|&v| v <= limit)
            .ok_or(Fault::VersionExhausted)?;
        counts.cas();
        control.enter();
        if version::cas::<H>(&self.seq, snapshot, snapshot + 1).is_ok() {
            Ok(Some(next))
        } else {
            control.leave();
            Ok(None)
        }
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
    fn commit_with_limit(mut self, limit: Version) -> Result<(), Fault> {
        let Scratch { log, counts } = &mut *self.scratch;
        let writes = log.writes();
        if writes.is_empty() {
            return Ok(());
        }
        let pins = self
            .layout
            .destinations::<W, _>(&self.store.cells, writes)?;
        let cell = pins.lookup();
        let next =
            match self
                .store
                .try_acquire::<H>(self.snapshot, limit, &mut self.control, counts)?
            {
                Some(next) => next,
                None => {
                    let snapshot = self
                        .store
                        .revalidate::<H>(&self.layout, log.reads(), counts)?;
                    self.store
                        .try_acquire::<H>(snapshot, limit, &mut self.control, counts)?
                        .ok_or(Fault::Conflict(ConflictReason::WriteLock))?
                }
            };
        // Only write() populated this log, checking every slot against
        // this store. No fallible work remains while the sequence is odd.
        for (i, write) in writes.iter().enumerate() {
            atomic::store::<H>(norec_value(cell(i, write.slot)), write.value);
        }
        version::store::<H>(&self.store.seq, next);
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H, D, L, G: Region> Drop
    for Tx<'_, N, R, W, H, D, L, G>
{
    fn drop(&mut self) {
        self.scratch.log.reset();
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
        let Scratch { log, counts } = &mut *self.scratch;
        match log.read_with_scan(slot, || counts.scan())? {
            Read::Pending(value) => Ok(value),
            Read::Shared(observation) => {
                let mut value = atomic::candidate::<H>(slot, norec_value(&cell));
                if version::load::<H>(&self.store.seq) != self.snapshot {
                    self.snapshot =
                        self.store
                            .revalidate::<H>(&self.layout, observation.reads(), counts)?;
                    // The first candidate may predate the new snapshot.
                    value = atomic::candidate::<H>(slot, norec_value(&cell));
                    if version::load::<H>(&self.store.seq) != self.snapshot {
                        return Err(Fault::Conflict(ConflictReason::Read));
                    }
                }
                observation.record(value, ())
            }
        }
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.layout.get(&self.store.cells, slot)?;
        let Scratch { log, counts } = &mut *self.scratch;
        log.write_with_scan(slot, value, (), || counts.scan())
    }

    fn commit(self) -> Result<(), Fault> {
        let limit = MAX_SEQUENCE;
        #[cfg(any(test, feature = "test-hooks"))]
        let limit = version::limit::<H>(limit);
        self.commit_with_limit(limit)
    }

    fn abort(self) {
        drop(self);
    }
}

#[cfg(test)]
#[path = "norec/tests.rs"]
mod tests;
