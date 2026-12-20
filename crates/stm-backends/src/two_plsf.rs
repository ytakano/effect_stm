//! Bounded two-phase locking with 2PLSF's first-conflict priorities.
//! Read and write rights are held until publication or abort. A provisional
//! writer blocks new readers, but may only publish after existing readers
//! leave. Priority affects waiting only, never authority to access a value.

use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{Counts, Diagnostics},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Fault, Log, Read, Rebase, RebaseError};

const SLOTS: usize = u32::BITS as usize;
const ADMISSION_TRIES: usize = 4;
const PRIORITY_TRIES: usize = 2;
const POLLS: usize = 4;

/// Up to 32 active attempts per store. Each new attempt starts unranked.
/// Bounded waiting and fresh priority on retry provide no starvation bound.
pub type TwoPlsf = Bounded<Native, ()>;

/// Counts CAS attempts and log/priority entries examined. No read-set
/// revalidation is needed. Fetch-or and fetch-and are not CAS operations.
pub type TwoPlsfWithCounters = Bounded<Native, Counts>;

pub struct Bounded<H, D>(PhantomData<(H, D)>);

// Both lock fields lie within the endpoints checked for private placement.
#[repr(C)]
struct Cell {
    value: AtomicU32,
    readers: AtomicU32,
    writer: AtomicU32,
}

pub struct Store<const N: usize> {
    cells: [Cell; N],
    active: AtomicU32,
    clock: AtomicU32,
    announced: [AtomicU32; SLOTS],
}

impl TwoPlsf {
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

struct Worker<'a, const N: usize, H> {
    store: &'a Store<N>,
    bit: u32,
    priority: u32,
    hook: PhantomData<H>,
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H: Observer, D> {
    worker: Worker<'a, N, H>,
    scratch: &'a mut Scratch<R, W, D>,
    acquired: usize,
}

impl<H: Observer, D: Diagnostics> Backend for Bounded<H, D> {
    const ID: &'static str = if D::ENABLED {
        "2plsf-bounded-diagnostic"
    } else {
        "2plsf-bounded"
    };
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            cells: initial.map(|v| Cell {
                value: AtomicU32::new(v),
                readers: AtomicU32::new(0),
                writer: AtomicU32::new(0),
            }),
            active: AtomicU32::new(0),
            clock: AtomicU32::new(1),
            announced: [const { AtomicU32::new(0) }; SLOTS],
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(|c| c.value.into_inner())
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
        scratch.log.reset();
        for _ in 0..ADMISSION_TRIES {
            let used = atomic::load::<H>(&store.active);
            let Some(bit) = 1u32.checked_shl(used.trailing_ones()) else {
                break;
            };
            scratch.counts.cas();
            if atomic::cas::<H>(&store.active, used, used | bit).is_ok() {
                return Ok(Tx {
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

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::FixedFixture for Bounded<H, D> {
    type Instrumented<T: Observer> = Bounded<T, D>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N> {
        let store = Self::init(initial);
        atomic::reset(&store.clock, u32::MAX - 2);
        store
    }
}

impl<H: Observer, D: Diagnostics> Rebase for Bounded<H, D> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        if atomic::load::<Native>(&store.active) != 0 {
            return Err(RebaseError::Registered);
        }
        for rank in &store.announced {
            if atomic::load::<Native>(rank) != 0 {
                return Err(RebaseError::Registered);
            }
        }
        for cell in &store.cells {
            if atomic::load::<Native>(&cell.readers) != 0
                || atomic::load::<Native>(&cell.writer) != 0
            {
                return Err(RebaseError::Locked);
            }
        }
        // An old priority cannot be compared with a reused one.
        atomic::reset(&store.clock, 1);
        Ok(())
    }
}

impl<const N: usize, H: Observer> Worker<'_, N, H> {
    fn announcement(&self, bit: u32) -> &AtomicU32 {
        &self.store.announced[bit.trailing_zeros() as usize]
    }

    fn rank(&mut self, reason: ConflictReason, counts: &mut impl Diagnostics) -> Result<(), Fault> {
        if self.priority != 0 {
            return Ok(());
        }
        let clock = &self.store.clock;
        for _ in 0..PRIORITY_TRIES {
            let stamp = atomic::load::<H>(clock);
            let next = stamp.checked_add(1).ok_or(Fault::VersionExhausted)?;
            #[cfg(any(test, feature = "test-hooks"))]
            if H::COUNTER_LIMIT != u64::MAX && u64::from(next) > H::COUNTER_LIMIT {
                return Err(Fault::VersionExhausted);
            }
            counts.cas();
            if atomic::cas::<H>(clock, stamp, next).is_ok() {
                self.priority = stamp;
                atomic::store::<H>(self.announcement(self.bit), stamp);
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
            let rank = atomic::load::<H>(slot);
            if rank != 0 && rank < self.priority {
                // The slot might have been recycled. Confirm both the
                // conflicting claim and its non-repeating announced rank.
                let conflicts = atomic::load::<H>(&cell.writer) == bit
                    || (writing && atomic::load::<H>(&cell.readers) & bit != 0);
                if conflicts && atomic::load::<H>(slot) == rank {
                    return true;
                }
            }
        }
        false
    }

    // This worker alone changes its bit. Looking it up separately keeps
    // the fetch-or result unused while preserving concurrent arrivals.
    fn arrive(&self, cell: &Cell) -> bool {
        if atomic::load::<H>(&cell.readers) & self.bit != 0 {
            return false;
        }
        atomic::set_bit::<H>(&cell.readers, self.bit);
        true
    }

    fn read_lock(&mut self, cell: &Cell, counts: &mut impl Diagnostics) -> Result<bool, Fault> {
        if !self.arrive(cell) {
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
            if poll == POLLS {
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
                    Err(writer) => peers = writer,
                }
            }
            peers |= atomic::load::<H>(&cell.readers) & !self.bit;
            if owned && peers == 0 {
                result = Ok(());
                break;
            }
            if poll == POLLS {
                break;
            }
            if let Err(error) = self.rank(reason, counts) {
                result = Err(error);
                break;
            }
            if poll == 0 {
                // A waiting writer is also visible in the reader mask.
                // An upgrade keeps its original read right throughout.
                waiting = self.arrive(cell);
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

impl<const N: usize, const R: usize, const W: usize, H: Observer, D> Tx<'_, N, R, W, H, D> {
    fn release(&mut self) {
        let worker = &mut self.worker;
        if worker.bit == 0 {
            return;
        }
        let store = worker.store;
        for entry in self.scratch.log.writes().iter().take(self.acquired) {
            atomic::store::<H>(&store.cells[entry.slot].writer, 0);
        }
        for entry in self.scratch.log.reads() {
            atomic::clear_bit::<H>(&store.cells[entry.slot].readers, worker.bit);
        }
        if worker.priority != 0 {
            atomic::store::<H>(worker.announcement(worker.bit), 0);
        }
        // All provisional claims have already been removed locally.
        // No further access to any shared slot after releasing the bit.
        atomic::clear_bit::<H>(&store.active, worker.bit);
        worker.bit = 0;
        self.scratch.log.reset();
    }

    fn prepare(&mut self) -> Result<(), Fault>
    where
        D: Diagnostics,
    {
        let Scratch { log, counts } = &mut *self.scratch;
        let store = self.worker.store;
        for (slot, _) in log.sorted_write_metadata() {
            self.worker.write_lock(&store.cells[slot], counts)?;
            self.acquired += 1;
        }
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D> Drop
    for Tx<'_, N, R, W, H, D>
{
    fn drop(&mut self) {
        self.release();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D: Diagnostics> Attempt
    for Tx<'_, N, R, W, H, D>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self
            .worker
            .store
            .cells
            .get(slot)
            .ok_or(Fault::OutOfBounds)?;
        let Scratch { log, counts } = &mut *self.scratch;
        match log.read_with_scan(slot, || counts.scan())? {
            Read::Pending(value) => Ok(value),
            Read::Shared(observation) => {
                let fresh = self.worker.read_lock(cell, counts)?;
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
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        let Scratch { log, counts } = &mut *self.scratch;
        log.write_with_scan(slot, value, (), || counts.scan())
    }

    fn commit(mut self) -> Result<(), Fault> {
        if let Err(error) = self.prepare() {
            self.release();
            return Err(error);
        }
        // Serialization point. All distinct writes are locked, all reads
        // remain protected, and every slot was checked before publication.
        for entry in self.scratch.log.writes() {
            atomic::store::<H>(&self.worker.store.cells[entry.slot].value, entry.value);
        }
        self.release();
        Ok(())
    }

    fn abort(mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests;
