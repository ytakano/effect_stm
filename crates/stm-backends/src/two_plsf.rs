//! Bounded two-phase locking with 2PLSF's first-conflict priorities.
//! Read and write rights are held until publication or abort. A provisional
//! writer blocks new readers, but may only publish after existing readers
//! leave. Priority affects waiting only, never authority to access a value.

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

const SLOTS: usize = u32::BITS as usize;
const ADMISSION_TRIES: usize = 4;
const PRIORITY_TRIES: usize = 2;
const POLLS: usize = 4;

/// Up to 32 active attempts per store. Each new attempt starts unranked.
/// Bounded waiting and fresh priority on retry provide no starvation bound.
/// Choose [`TwoPlsfNoWait`] to enable local control.
///
/// ```compile_fail,E0277
/// use stm_backends::{Controlled, NoControl};
/// # #[cfg(feature = "version32")]
/// # use stm_backends::TwoPlsf32 as TwoPlsf;
/// # #[cfg(not(feature = "version32"))]
/// # use stm_backends::TwoPlsf;
/// fn backend<B: stm_spi::Backend>() {}
/// backend::<Controlled<TwoPlsf, NoControl>>();
/// ```
pub type TwoPlsf = Bounded<Native, ()>;

/// Counts CAS attempts and log/priority entries examined. No read-set
/// revalidation is needed. Fetch-or and fetch-and are not CAS operations.
pub type TwoPlsfWithCounters = Bounded<Native, Counts>;

/// Fixed-store variant that aborts on the first conflicting claim.
/// It never issues a priority or polls a peer. Admission is unchanged.
/// Only this variant supports local execution control.
pub type TwoPlsfNoWait = Bounded<Native, (), false>;
pub type TwoPlsfNoWaitWithCounters = Bounded<Native, Counts, false>;

pub struct Bounded<H, D, const WAIT: bool = true>(PhantomData<(H, D)>);

// Both lock fields lie within the endpoints checked for private placement.
#[repr(C)]
pub struct Cell {
    value: AtomicU32,
    readers: AtomicU32,
    writer: AtomicU32,
}

pub struct Store<const N: usize> {
    cells: [Cell; N],
    active: AtomicU32,
    clock: AtomicVersion,
    announced: [AtomicVersion; SLOTS],
}

impl<const WAIT: bool> Bounded<Native, (), WAIT> {
    /// Byte offsets of the value and writer word bracketing the reader mask.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            let base = core::mem::offset_of!(Store<N>, cells) + slot * size_of::<Cell>();
            (
                base + core::mem::offset_of!(Cell, value),
                Some(base + core::mem::offset_of!(Cell, writer)),
            )
        })
    }
}

pub struct Scratch<const R: usize, const W: usize, D> {
    log: Log<R, W>,
    counts: D,
}

struct Worker<'a, const N: usize, H, const WAIT: bool> {
    store: &'a Store<N>,
    bit: u32,
    priority: Version,
    hook: PhantomData<H>,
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
    const WAIT: bool = true,
> {
    control: G,
    layout: L,
    worker: Worker<'a, N, H, WAIT>,
    scratch: &'a mut Scratch<R, W, D>,
    acquired: usize,
}

impl<H: Observer, D: Diagnostics, const WAIT: bool> Backend for Bounded<H, D, WAIT> {
    const ID: &'static str = if WAIT {
        backend_id!("2plsf-bounded", Version, D::ENABLED)
    } else {
        backend_id!("2plsf-no-wait", Version, D::ENABLED)
    };
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        Tx<'a, N, R, W, H, D, (), (), WAIT>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            cells: initial.map(TwoPlsf::init_cell),
            active: AtomicU32::new(0),
            clock: AtomicVersion::new(1),
            announced: [const { AtomicVersion::new(0) }; SLOTS],
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(TwoPlsf::into_value)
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

impl<C: stm_spi::LocalControl, H: Observer, D: Diagnostics> Controllable<C>
    for Bounded<H, D, false>
{
    type ControlledTx<'a, const N: usize, const R: usize, const W: usize> =
        Tx<'a, N, R, W, H, D, (), Held<C>, false>;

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
    const WAIT: bool,
> Tx<'a, N, R, W, H, D, L, G, WAIT>
{
    fn begin(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        layout: L,
    ) -> Result<Self, Fault> {
        scratch.log.reset();
        for _ in 0..ADMISSION_TRIES {
            let used = atomic::load::<H>(&store.active);
            let Some(bit) = 1u32.checked_shl(used.trailing_ones()) else {
                break;
            };
            scratch.counts.cas();
            if atomic::cas::<H>(&store.active, used, used | bit).is_ok() {
                return Ok(Tx {
                    control: G::default(),
                    layout,
                    worker: Worker {
                        store,
                        bit,
                        priority: 0,
                        hook: PhantomData,
                    },
                    scratch,
                    acquired: 0,
                });
            }
        }
        Err(Fault::Conflict(ConflictReason::Begin))
    }
}

impl<H: Observer, D: Diagnostics> SegmentedBackend for Bounded<H, D> {
    type Cell = Cell;
    fn init_cell(value: u32) -> Cell {
        Cell {
            value: AtomicU32::new(value),
            readers: AtomicU32::new(0),
            writer: AtomicU32::new(0),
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
impl<H: Observer, D: Diagnostics, const WAIT: bool> crate::model::FixedFixture
    for Bounded<H, D, WAIT>
{
    type Instrumented<T: Observer> = Bounded<T, D, WAIT>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N> {
        let store = Self::init(initial);
        version::reset(&store.clock, Version::MAX - 2);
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
            version::image(&store.clock),
            store.cells.each_ref().map(Self::cell_image),
        )
    }

    fn cell_image(cell: &Cell) -> (u32, u64) {
        (
            atomic::load::<Native>(&cell.value),
            u64::from(atomic::load::<Native>(&cell.writer)),
        )
    }
}

/// A new orphaned lock for negative owner-side maintenance tests.
#[cfg(feature = "test-hooks")]
pub fn two_plsf_locked_cell(value: u32) -> Cell {
    let cell = TwoPlsf::init_cell(value);
    atomic::reset(&cell.writer, 1);
    cell
}

/// A fresh fixture with an advanced clock and its last cell locked.
#[cfg(feature = "test-hooks")]
pub fn two_plsf_locked_prefix<const N: usize>(initial: [u32; N]) -> Store<N> {
    let store = TwoPlsf::init(initial);
    version::reset(&store.clock, 2);
    if let Some(cell) = store.cells.last() {
        atomic::reset(&cell.writer, 1);
    }
    store
}

impl<H: Observer, D: Diagnostics, const WAIT: bool> Rebase for Bounded<H, D, WAIT> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        if atomic::load::<Native>(&store.active) != 0 {
            return Err(RebaseError::Registered);
        }
        for rank in &store.announced {
            if version::load::<Native>(rank) != 0 {
                return Err(RebaseError::Registered);
            }
        }
        TwoPlsf::check_segment(&store.cells, false)?;
        // An old priority cannot be compared with a reused one.
        version::reset(&store.clock, 1);
        Ok(())
    }
}

impl<H: Observer, D: Diagnostics> SegmentedRebase for Bounded<H, D> {
    fn fixed_word<const N: usize>(store: &mut Store<N>, slot: usize) -> Option<u32> {
        Some(atomic::load::<Native>(&store.cells.get(slot)?.value))
    }

    fn check_segment(cells: &[Cell], _: bool) -> Result<(), RebaseError> {
        for cell in cells {
            if atomic::load::<Native>(&cell.readers) != 0
                || atomic::load::<Native>(&cell.writer) != 0
            {
                return Err(RebaseError::Locked);
            }
        }
        Ok(())
    }

    // Unlocked cells already have their initial metadata.
    fn reset_segment(_: &mut [Cell]) {}
}

impl<const N: usize, H: Observer, const WAIT: bool> Worker<'_, N, H, WAIT> {
    fn announcement(&self, bit: u32) -> &AtomicVersion {
        &self.store.announced[bit.trailing_zeros() as usize]
    }

    fn rank(&mut self, reason: ConflictReason, counts: &mut impl Diagnostics) -> Result<(), Fault> {
        if self.priority != 0 {
            return Ok(());
        }
        let clock = &self.store.clock;
        for _ in 0..PRIORITY_TRIES {
            let stamp = version::load::<H>(clock);
            let next = stamp.checked_add(1).ok_or(Fault::VersionExhausted)?;
            #[cfg(any(test, feature = "test-hooks"))]
            if next > version::limit::<H>(Version::MAX) {
                return Err(Fault::VersionExhausted);
            }
            counts.cas();
            if version::cas::<H>(clock, stamp, next).is_ok() {
                self.priority = stamp;
                version::store::<H>(self.announcement(self.bit), stamp);
                return Ok(());
            }
        }
        Err(Fault::Conflict(reason))
    }

    fn older_peer(
        &self,
        cell: &Cell,
        mut peers: u32,
        writing: bool,
        counts: &mut impl Diagnostics,
    ) -> bool {
        while peers != 0 {
            let bit = 1 << peers.trailing_zeros();
            peers &= !bit;
            let slot = self.announcement(bit);
            counts.scan();
            let rank = version::load::<H>(slot);
            if rank != 0 && rank < self.priority {
                // The slot might have been recycled. Confirm both the
                // conflicting claim and its non-repeating announced rank.
                let conflicts = atomic::load::<H>(&cell.writer) == bit
                    || (writing && atomic::load::<H>(&cell.readers) & bit != 0);
                if conflicts && version::load::<H>(slot) == rank {
                    return true;
                }
            }
        }
        false
    }

    // This worker alone changes its bit. Looking it up separately keeps
    // the fetch-or result unused while preserving concurrent arrivals.
    fn arrive(&self, cell: &Cell, control: &mut impl Region) -> bool {
        if atomic::load::<H>(&cell.readers) & self.bit != 0 {
            return false;
        }
        control.enter();
        atomic::set_bit::<H>(&cell.readers, self.bit);
        true
    }

    fn read_lock(
        &mut self,
        cell: &Cell,
        counts: &mut impl Diagnostics,
        control: &mut impl Region,
    ) -> Result<bool, Fault> {
        if !self.arrive(cell, control) {
            // Repeated read. A newly announced writer must wait for us.
            return Ok(false);
        }
        let reason = ConflictReason::Read;
        let mut failure = Fault::Conflict(reason);
        for poll in 0..=POLLS {
            let writer = atomic::load::<H>(&cell.writer);
            if writer == 0 {
                return Ok(true);
            }
            if !WAIT || poll == POLLS {
                break;
            }
            if let Err(error) = self.rank(reason, counts) {
                failure = error;
                break;
            }
            if self.older_peer(cell, writer, false, counts) {
                break;
            }
            core::hint::spin_loop();
        }
        atomic::clear_bit::<H>(&cell.readers, self.bit);
        Err(failure)
    }

    fn write_lock(&mut self, cell: &Cell, counts: &mut impl Diagnostics) -> Result<(), Fault> {
        let reason = ConflictReason::WriteLock;
        let mut result = Err(Fault::Conflict(reason));
        let mut owned = false;
        let mut waiting = false;
        for poll in 0..=POLLS {
            let mut peers = 0;
            if !owned {
                counts.cas();
                match atomic::cas::<H>(&cell.writer, 0, self.bit) {
                    Ok(_) => owned = true,
                    Err(_) if !WAIT => return result,
                    Err(writer) => peers = writer,
                }
            }
            peers |= atomic::load::<H>(&cell.readers) & !self.bit;
            if owned && peers == 0 {
                result = Ok(());
                break;
            }
            if !WAIT || poll == POLLS {
                break;
            }
            if let Err(error) = self.rank(reason, counts) {
                result = Err(error);
                break;
            }
            if poll == 0 {
                // A waiting writer is also visible in the reader mask.
                // An upgrade keeps its original read right throughout.
                waiting = self.arrive(cell, &mut ());
            }
            if self.older_peer(cell, peers, true, counts) {
                break;
            }
            core::hint::spin_loop();
        }
        if waiting {
            atomic::clear_bit::<H>(&cell.readers, self.bit);
        }
        if owned && result.is_err() {
            atomic::store::<H>(&cell.writer, 0);
        }
        result
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D,
    L: Layout<Cell>,
    G: Region,
    const WAIT: bool,
> Tx<'_, N, R, W, H, D, L, G, WAIT>
{
    fn release(&mut self) {
        let worker = &mut self.worker;
        if worker.bit == 0 {
            return;
        }
        let store = worker.store;
        for entry in self.scratch.log.writes().iter().take(self.acquired) {
            let cell = self
                .layout
                .get(&store.cells, entry.slot)
                .expect("writer remains pinned");
            atomic::store::<H>(&cell.writer, 0);
        }
        for entry in self.scratch.log.reads() {
            let cell = self
                .layout
                .get(&store.cells, entry.slot)
                .expect("reader remains pinned");
            atomic::clear_bit::<H>(&cell.readers, worker.bit);
        }
        self.leave();
    }

    fn leave(&mut self) {
        let worker = &mut self.worker;
        if WAIT && worker.priority != 0 {
            version::store::<H>(worker.announcement(worker.bit), 0);
        }
        // All provisional claims have already been removed locally.
        // No further access to any shared slot after releasing the bit.
        atomic::clear_bit::<H>(&worker.store.active, worker.bit);
        worker.bit = 0;
        self.scratch.log.reset();
    }

    fn prepare(&mut self) -> Result<(), Fault>
    where
        D: Diagnostics,
    {
        let Scratch { log, counts } = &mut *self.scratch;
        let store = self.worker.store;
        let writing = !log.writes().is_empty();
        let writes = log.sorted_write_metadata();
        if writing {
            self.control.enter();
        }
        for (slot, _) in writes {
            if L::SEGMENTED {
                let cell = self.layout.get(&store.cells, slot)?;
                self.worker.write_lock(&cell, counts)?;
            } else {
                self.worker.write_lock(&store.cells[slot], counts)?;
            }
            self.acquired += 1;
        }
        Ok(())
    }

    fn publish_segmented(&self) -> Result<(), Fault> {
        let cells = &self.worker.store.cells;
        let writes = self.scratch.log.writes();
        let reads = self.scratch.log.reads();
        let write_pins = self.layout.destinations::<W, _>(cells, writes)?;
        // Even read-only slots must be pinned for the release pass. No
        // external lookup can run once the first value has been stored.
        let read_pins = if reads.is_empty() {
            None
        } else {
            Some(self.layout.destinations::<R, _>(cells, reads)?)
        };
        let writer = write_pins.lookup();
        let reader = read_pins.as_ref().map(Destinations::lookup);
        for (i, entry) in writes.iter().enumerate() {
            atomic::store::<H>(&writer(i, entry.slot).value, entry.value);
        }
        for (i, entry) in writes.iter().enumerate() {
            atomic::store::<H>(&writer(i, entry.slot).writer, 0);
        }
        if let Some(reader) = reader {
            for (i, entry) in reads.iter().enumerate() {
                atomic::clear_bit::<H>(&reader(i, entry.slot).readers, self.worker.bit);
            }
        }
        Ok(())
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D,
    L: Layout<Cell>,
    G: Region,
    const WAIT: bool,
> Drop for Tx<'_, N, R, W, H, D, L, G, WAIT>
{
    fn drop(&mut self) {
        self.release();
    }
}

impl_log_access!(
    Tx<'_, N, R, W, H, D, L, G, WAIT>,
    G: Region, const WAIT: bool, H: Observer, D: Diagnostics, L: Layout<Cell>
);

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
    const WAIT: bool,
> Attempt for Tx<'_, N, R, W, H, D, L, G, WAIT>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.layout.get(&self.worker.store.cells, slot)?;
        let Scratch { log, counts } = &mut *self.scratch;
        match log.read_with_scan(slot, || counts.scan())? {
            Read::Pending(value) => Ok(value),
            Read::Shared(observation) => {
                let fresh = self.worker.read_lock(&cell, counts, &mut self.control)?;
                let value = atomic::candidate::<H>(slot, &cell.value);
                let result = observation.record(value, ());
                if fresh && result.is_err() {
                    atomic::clear_bit::<H>(&cell.readers, self.worker.bit);
                }
                result
            }
        }
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.layout.get(&self.worker.store.cells, slot)?;
        let Scratch { log, counts } = &mut *self.scratch;
        log.write_with_scan(slot, value, (), || counts.scan())
    }

    fn commit(mut self) -> Result<(), Fault> {
        if let Err(error) = self.prepare() {
            self.release();
            return Err(error);
        }
        // An update serializes once the last lock has been acquired.
        if L::SEGMENTED && !self.scratch.log.writes().is_empty() {
            if let Err(error) = self.publish_segmented() {
                self.release();
                return Err(error);
            }
            self.leave();
        } else {
            // Fixed slots were checked before logging. The fixed layout
            // can reuse the ordinary release pass without a guard lookup.
            for entry in self.scratch.log.writes() {
                atomic::store::<H>(&self.worker.store.cells[entry.slot].value, entry.value);
            }
            self.release();
        }
        Ok(())
    }

    fn abort(mut self) {
        self.release();
    }
}

#[cfg(test)]
#[path = "two_plsf/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "two_plsf/segmented_tests.rs"]
mod segmented_tests;
