//! Bounded NOrec. Each shared read belongs to the last confirmed even
//! sequence. Moving to a newer snapshot requires every earlier observation
//! to hold throughout a stable sequence, including reads later overwritten.
//! A read-only attempt can finish at its last snapshot. An update takes
//! exclusive ownership by changing that snapshot to odd and serializes at
//! publication of the next even sequence. Failed attempts own no resources.

use crate::layout::{Destinations, Layout, Segments};
use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{Counts, Diagnostics},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Entry, Fault, Log, Read};
use stm_spi::{Rebase, RebaseError, SegmentGuard, SegmentedBackend, SegmentedRebase};

const MAX_SEQUENCE: u32 = u32::MAX - 1;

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
    seq: AtomicU32,
    cells: [AtomicU32; N],
}

impl Norec {
    /// Byte offset of the value. There is no per-cell lock.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            (
                core::mem::offset_of!(Store<N>, cells) + slot * size_of::<AtomicU32>(),
                None,
            )
        })
    }
}

pub struct Scratch<const R: usize, const W: usize, D> {
    log: Log<R, W>,
    counts: D,
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H, D, L = ()> {
    layout: L,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, D>,
    snapshot: u32,
    hook: PhantomData<H>,
}

impl<H: Observer, D: Diagnostics> Backend for Bounded<H, D> {
    const ID: &'static str = if D::ENABLED {
        "norec-bounded-diagnostic"
    } else {
        "norec-bounded"
    };
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            seq: AtomicU32::new(0),
            cells: initial.map(AtomicU32::new),
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(AtomicU32::into_inner)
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
        // Exclusive access rules out changes between inspection and reset.
        if atomic::load::<Native>(&store.seq) & 1 != 0 {
            return Err(RebaseError::Locked);
        }
        atomic::reset(&store.seq, 0);
        Ok(())
    }
}

impl<H: Observer, D: Diagnostics> SegmentedRebase for Bounded<H, D> {
    fn fixed_word<const N: usize>(store: &mut Store<N>, slot: usize) -> Option<u32> {
        Some(atomic::load::<Native>(store.cells.get(slot)?))
    }

    // The one sequence in the fixed store covers every segment.
    fn check_segment(_: &[AtomicU32], _: bool) -> Result<(), RebaseError> {
        Ok(())
    }

    fn reset_segment(_: &mut [AtomicU32]) {}
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::SegmentFixture for Bounded<H, D> {
    fn near_limit<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            seq: AtomicU32::new(MAX_SEQUENCE - 4),
            cells: initial.map(AtomicU32::new),
        }
    }

    fn fixed_image<const N: usize>(store: &Store<N>) -> (u32, [(u32, u32); N]) {
        (
            atomic::load::<Native>(&store.seq),
            store.cells.each_ref().map(Self::cell_image),
        )
    }

    fn cell_image(cell: &AtomicU32) -> (u32, u32) {
        (atomic::load::<Native>(cell), 0)
    }
}

impl<H: Observer, D: Diagnostics> SegmentedBackend for Bounded<H, D> {
    type Cell = AtomicU32;
    fn init_cell(value: u32) -> AtomicU32 {
        AtomicU32::new(value)
    }
    fn into_value(cell: AtomicU32) -> u32 {
        cell.into_inner()
    }

    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<AtomicU32>> =
        Tx<'a, N, R, W, H, D, Segments<G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<AtomicU32>,
    >(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        Tx::begin(store, scratch, Segments(guard))
    }
}

impl<'a, const N: usize, const R: usize, const W: usize, H: Observer, D, L: Layout<AtomicU32>>
    Tx<'a, N, R, W, H, D, L>
{
    fn begin(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        layout: L,
    ) -> Result<Self, Fault> {
        // A forgotten SPI guard may have left entries for another store.
        scratch.log.reset();
        let snapshot = atomic::load::<H>(&store.seq);
        if snapshot & 1 != 0 {
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        Ok(Tx {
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
        layout: &impl Layout<AtomicU32>,
        reads: &[Entry<()>],
        counts: &mut impl Diagnostics,
    ) -> Result<u32, Fault> {
        let conflict = Fault::Conflict(ConflictReason::Validation);
        counts.validation();
        let seq = atomic::load::<H>(&self.seq);
        if seq & 1 != 0 {
            return Err(conflict);
        }
        for read in reads {
            counts.scan();
            let cell = layout.get(&self.cells, read.slot)?;
            if atomic::candidate::<H>(read.slot, &cell) != read.value {
                return Err(conflict);
            }
        }
        if atomic::load::<H>(&self.seq) != seq {
            return Err(conflict);
        }
        Ok(seq)
    }

    fn try_acquire<H: Observer>(
        &self,
        snapshot: u32,
        limit: u32,
        counts: &mut impl Diagnostics,
    ) -> Result<Option<u32>, Fault> {
        let next = snapshot
            .checked_add(2)
            .filter(|&v| v <= limit)
            .ok_or(Fault::VersionExhausted)?;
        counts.cas();
        Ok(atomic::cas::<H>(&self.seq, snapshot, snapshot + 1)
            .ok()
            .map(|_| next))
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<AtomicU32>,
> Tx<'_, N, R, W, H, D, L>
{
    fn commit_with_limit(self, limit: u32) -> Result<(), Fault> {
        let Scratch { log, counts } = &mut *self.scratch;
        let writes = log.writes();
        if writes.is_empty() {
            return Ok(());
        }
        let pins = self
            .layout
            .destinations::<W, _>(&self.store.cells, writes)?;
        let cell = pins.lookup();
        let next = match self.store.try_acquire::<H>(self.snapshot, limit, counts)? {
            Some(next) => next,
            None => {
                let snapshot = self
                    .store
                    .revalidate::<H>(&self.layout, log.reads(), counts)?;
                self.store
                    .try_acquire::<H>(snapshot, limit, counts)?
                    .ok_or(Fault::Conflict(ConflictReason::WriteLock))?
            }
        };
        // Only write() populated this log, checking every slot against
        // this store. No fallible work remains while the sequence is odd.
        for (i, write) in writes.iter().enumerate() {
            atomic::store::<H>(cell(i, write.slot), write.value);
        }
        atomic::store::<H>(&self.store.seq, next);
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H, D, L> Drop for Tx<'_, N, R, W, H, D, L> {
    fn drop(&mut self) {
        self.scratch.log.reset();
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<AtomicU32>,
> Attempt for Tx<'_, N, R, W, H, D, L>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.layout.get(&self.store.cells, slot)?;
        let Scratch { log, counts } = &mut *self.scratch;
        match log.read_with_scan(slot, || counts.scan())? {
            Read::Pending(value) => Ok(value),
            Read::Shared(observation) => {
                let mut value = atomic::candidate::<H>(slot, &cell);
                if atomic::load::<H>(&self.store.seq) != self.snapshot {
                    self.snapshot =
                        self.store
                            .revalidate::<H>(&self.layout, observation.reads(), counts)?;
                    // The first candidate may predate the new snapshot.
                    value = atomic::candidate::<H>(slot, &cell);
                    if atomic::load::<H>(&self.store.seq) != self.snapshot {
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
        let limit = limit.min(H::COUNTER_LIMIT.try_into().unwrap_or(limit));
        self.commit_with_limit(limit)
    }

    fn abort(self) {
        drop(self);
    }
}

#[cfg(test)]
mod tests;
