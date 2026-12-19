//! Bounded NOrec. Each shared read belongs to the last confirmed even
//! sequence. Moving to a newer snapshot requires every earlier observation
//! to hold throughout a stable sequence, including reads later overwritten.
//! A read-only attempt can finish at its last snapshot. An update takes
//! exclusive ownership by changing that snapshot to odd and serializes at
//! publication of the next even sequence. Failed attempts own no resources.

use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{Counts, Diagnostics},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Entry, Fault, Log, Read};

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

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H, D> {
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
        // A forgotten SPI guard may have left entries for another store.
        scratch.log.reset();
        let snapshot = atomic::load::<H>(&store.seq);
        if snapshot & 1 != 0 {
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        Ok(Tx {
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
            if atomic::candidate::<H>(read.slot, &self.cells[read.slot]) != read.value {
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

impl<const N: usize, const R: usize, const W: usize, H: Observer, D: Diagnostics>
    Tx<'_, N, R, W, H, D>
{
    fn commit_with_limit(self, limit: u32) -> Result<(), Fault> {
        let Scratch { log, counts } = &mut *self.scratch;
        let writes = log.writes();
        if writes.is_empty() {
            return Ok(());
        }
        let next = match self.store.try_acquire::<H>(self.snapshot, limit, counts)? {
            Some(next) => next,
            None => {
                let snapshot = self.store.revalidate::<H>(log.reads(), counts)?;
                self.store
                    .try_acquire::<H>(snapshot, limit, counts)?
                    .ok_or(Fault::Conflict(ConflictReason::WriteLock))?
            }
        };
        // Only write() populated this log, checking every slot against
        // this store. No fallible work remains while the sequence is odd.
        for write in writes {
            atomic::store::<H>(&self.store.cells[write.slot], write.value);
        }
        atomic::store::<H>(&self.store.seq, next);
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H, D> Drop for Tx<'_, N, R, W, H, D> {
    fn drop(&mut self) {
        self.scratch.log.reset();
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
                let mut value = atomic::candidate::<H>(slot, cell);
                if atomic::load::<H>(&self.store.seq) != self.snapshot {
                    self.snapshot = self.store.revalidate::<H>(observation.reads(), counts)?;
                    // The first candidate may predate the new snapshot.
                    value = atomic::candidate::<H>(slot, cell);
                    if atomic::load::<H>(&self.store.seq) != self.snapshot {
                        return Err(Fault::Conflict(ConflictReason::Read));
                    }
                }
                observation.record(value, ())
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

    fn commit(self) -> Result<(), Fault> {
        self.commit_with_limit(MAX_SEQUENCE)
    }

    fn abort(self) {
        drop(self);
    }
}

#[cfg(test)]
mod tests;
