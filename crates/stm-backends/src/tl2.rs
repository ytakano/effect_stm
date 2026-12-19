//! Bounded TL2. A stable unlocked version no newer than the begin clock
//! belongs to that snapshot: later reservations have larger versions, and
//! all write locks precede reservation. A failed reservation or validation
//! publishes nothing. Successful updates serialize at reservation, once
//! every original observation is confirmed to hold there.

use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{Counts, Diagnostics},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Fault, Log, Read};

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

struct Cell {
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

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H: Observer, D> {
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
            cells: initial.map(|v| Cell {
                value: AtomicU32::new(v),
                lock: AtomicU32::new(0),
            }),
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
        // A forgotten SPI guard may have left entries for another store.
        scratch.log.reset();
        Ok(Tx {
            store,
            scratch,
            rv: atomic::load::<H>(&store.clock),
            acquired: 0,
            hook: PhantomData,
        })
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D> Tx<'_, N, R, W, H, D> {
    fn rollback(&mut self) {
        for entry in self.scratch.log.writes().iter().take(self.acquired) {
            atomic::store::<H>(&self.store.cells[entry.slot].lock, entry.metadata);
        }
        self.acquired = 0;
        self.scratch.log.reset();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D> Drop
    for Tx<'_, N, R, W, H, D>
{
    fn drop(&mut self) {
        self.rollback();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D: Diagnostics>
    Tx<'_, N, R, W, H, D>
{
    fn prepare(&mut self, limit: u32) -> Result<u32, Fault> {
        let Scratch { log, counts } = &mut *self.scratch;
        for (slot, saved) in log.sorted_write_metadata() {
            let lock = &self.store.cells[slot].lock;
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
            let word = atomic::load::<H>(&self.store.cells[read.slot].lock);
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
        let version = match self.prepare(limit) {
            Ok(version) => version,
            Err(fault) => {
                self.rollback();
                return Err(fault);
            }
        };
        // Every slot was bounds-checked against this store in write() and
        // visited in prepare(). No log mutation or failure after this point.
        let writes = self.scratch.log.writes();
        for entry in writes {
            atomic::store::<H>(&self.store.cells[entry.slot].value, entry.value);
        }
        for entry in writes {
            atomic::store::<H>(&self.store.cells[entry.slot].lock, version);
        }
        self.acquired = 0;
        self.scratch.log.reset();
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D: Diagnostics> Attempt
    for Tx<'_, N, R, W, H, D>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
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
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        let Scratch { log, counts } = &mut *self.scratch;
        log.write_with_scan(slot, value, 0, || counts.scan())
    }

    fn commit(self) -> Result<(), Fault> {
        self.commit_with_limit(MAX_VERSION)
    }

    fn abort(mut self) {
        self.rollback();
    }
}

#[cfg(test)]
mod tests;
