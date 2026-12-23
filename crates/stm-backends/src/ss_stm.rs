//! All successful hinted reads span the end of the prefetch pass. To extend
//! that snapshot, sample a new version first, then validate every old read.
//! A successful update serializes at its last lock acquisition: read/write
//! overlaps matched at CAS, and other reads still match during validation.

use crate::atomic::{self, Native, Observer};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Entry, Fault, Rebase, RebaseError};

const LOCKED: u32 = 1;
// All observed versions are even. This sentinel only occurs in the write log.
const BLIND: u32 = u32::MAX;

/// Experimental fixed-size STM with per-cell versioned locks and an optional
/// pass over known read addresses. No clock or reader registration is shared.
pub type SsStm = Bounded<Native>;

pub struct Bounded<H>(PhantomData<H>);

struct Cell {
    value: AtomicU32,
    version: AtomicU32,
}

pub struct Store<const N: usize> {
    cells: [Cell; N],
    // Keep distinct store addresses even for N = 0.
    _identity: u8,
}

#[derive(Clone, Copy, Default)]
struct Observation {
    slot: usize,
    version: u32,
    // Only commit can skip validation, after locking from this version.
    written: bool,
}

pub struct Scratch<const R: usize, const W: usize> {
    reads: [Observation; R],
    writes: [Entry<u32>; W],
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H: Observer> {
    hook: PhantomData<H>,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W>,
    read_len: usize,
    write_len: usize,
    seen: u64,
    // Unused hints occupy reads[next..end]. Consuming a duplicate or
    // a pending write can leave a gap after the active read prefix.
    next: usize,
    end: usize,
    acquired: usize,
}

impl<H: Observer> Backend for Bounded<H> {
    const ID: &'static str = "ss-stm";
    const PREFETCH_READS: bool = true;
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            cells: initial.map(|value| Cell {
                value: AtomicU32::new(value),
                version: AtomicU32::new(0),
            }),
            _identity: 0,
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(|cell| cell.value.into_inner())
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W> {
        Scratch {
            reads: [Observation::default(); R],
            writes: [Entry::default(); W],
        }
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
    ) -> Result<Tx<'a, N, R, W, H>, Fault> {
        Ok(Tx {
            hook: PhantomData,
            store,
            scratch,
            read_len: 0,
            write_len: 0,
            seen: 0,
            next: 0,
            end: 0,
            acquired: 0,
        })
    }
}

impl<H: Observer> Rebase for Bounded<H> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        if store
            .cells
            .iter()
            .any(|cell| atomic::load::<Native>(&cell.version) & LOCKED != 0)
        {
            return Err(RebaseError::Locked);
        }
        for cell in &store.cells {
            atomic::reset(&cell.version, 0);
        }
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer> Tx<'_, N, R, W, H> {
    fn prepare(&mut self) -> Result<(), Fault> {
        let writes = &mut self.scratch.writes[..self.write_len];
        writes.sort_unstable_by_key(|write| write.slot);
        for write in writes {
            let word = &self.store.cells[write.slot].version;
            let old = if write.metadata == BLIND {
                atomic::load::<H>(word)
            } else {
                write.metadata
            };
            if old & LOCKED != 0 || atomic::cas::<H>(word, old, old | LOCKED).is_err() {
                return Err(Fault::Conflict(ConflictReason::WriteLock));
            }
            write.metadata = old;
            self.acquired += 1;
            old.checked_add(2).ok_or(Fault::VersionExhausted)?;
        }

        for read in &self.scratch.reads[..self.read_len] {
            // Each overlap was locked directly from its observed version.
            if !read.written
                && atomic::load::<H>(&self.store.cells[read.slot].version) != read.version
            {
                return Err(Fault::Conflict(ConflictReason::Validation));
            }
        }
        Ok(())
    }

    fn rollback(&mut self) {
        for write in &self.scratch.writes[..self.acquired] {
            atomic::store::<H>(&self.store.cells[write.slot].version, write.metadata);
        }
        self.acquired = 0;
    }

    fn extend_snapshot(&mut self, cell: &Cell) -> Result<u32, Fault> {
        // A new observation can overwrite any remaining hint. Even reads
        // with pending writes must span this new version load.
        self.end = 0;
        let version = atomic::load::<H>(&cell.version);
        for read in &self.scratch.reads[..self.read_len] {
            if atomic::load::<H>(&self.store.cells[read.slot].version) != read.version {
                return Err(Fault::Conflict(ConflictReason::Read));
            }
        }
        Ok(version)
    }

    fn write_other(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if let Some(write) = self.scratch.writes[..self.write_len]
            .iter_mut()
            .find(|write| write.slot == slot)
        {
            write.value = value;
            return Ok(());
        }
        let write = self
            .scratch
            .writes
            .get_mut(self.write_len)
            .ok_or(Fault::WriteFull)?;
        let metadata = self.scratch.reads[..self.read_len]
            .iter_mut()
            .find(|read| read.slot == slot)
            .map_or(BLIND, |read| {
                read.written = true;
                read.version
            });
        *write = Entry {
            slot,
            value,
            metadata,
        };
        self.write_len += 1;
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer> Drop for Tx<'_, N, R, W, H> {
    fn drop(&mut self) {
        self.rollback();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer> Attempt for Tx<'_, N, R, W, H> {
    fn prefetch_reads(&mut self, slots: &[usize]) {
        // Replacing a snapshot after the first observation would require
        // validating that observation against the new snapshot.
        if self.read_len != 0 {
            return;
        }
        self.next = 0;
        self.end = 0;
        for &slot in slots.iter().take(R) {
            if let Some(cell) = self.store.cells.get(slot) {
                self.scratch.reads[self.end] = Observation {
                    slot,
                    version: atomic::load::<H>(&cell.version),
                    written: false,
                };
                self.end += 1;
            }
        }
    }

    #[inline]
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
        let hinted = self.next < self.end && self.scratch.reads[self.next].slot == slot;
        if let Some(write) = self.scratch.writes[..self.write_len]
            .iter()
            .find(|write| write.slot == slot)
        {
            self.next += usize::from(hinted);
            return Ok(write.value);
        }
        // A clear bit proves absence. On a collision check the actual slot.
        let bit = 1u64.wrapping_shl(slot as u32);
        let repeated = self.seen & bit != 0
            && self.scratch.reads[..self.read_len]
                .iter()
                .any(|read| read.slot == slot);
        if self.read_len == R && !repeated {
            return Err(Fault::ReadFull);
        }
        let version = if hinted {
            self.scratch.reads[self.next].version
        } else {
            self.extend_snapshot(cell)?
        };
        let value = atomic::candidate::<H>(slot, &cell.value);
        if version & LOCKED != 0 || atomic::load::<H>(&cell.version) != version {
            return Err(Fault::Conflict(ConflictReason::Read));
        }
        // Versions cannot wrap. A repeat is covered by the common hint
        // snapshot or by extend_snapshot's validation of the original read.
        if !repeated {
            if !hinted || self.read_len != self.next {
                self.scratch.reads[self.read_len] = Observation {
                    slot,
                    version,
                    written: false,
                };
            }
            self.read_len += 1;
            self.seen |= bit;
        }
        self.next += usize::from(hinted);
        Ok(value)
    }

    #[inline]
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        // A blind write cannot later enter the read set: pending writes
        // win on every read. So an unmarked match is always a new write.
        let index = self.write_len;
        if index < self.read_len && index < W {
            let read = &mut self.scratch.reads[index];
            if read.slot == slot && !read.written {
                read.written = true;
                self.scratch.writes[index] = Entry {
                    slot,
                    value,
                    metadata: read.version,
                };
                self.write_len += 1;
                return Ok(());
            }
        }
        self.write_other(slot, value)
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
        for write in writes {
            atomic::store::<H>(&self.store.cells[write.slot].value, write.value);
        }
        for write in writes {
            atomic::store::<H>(&self.store.cells[write.slot].version, write.metadata + 2);
        }
        self.acquired = 0;
        Ok(())
    }

    fn abort(mut self) {
        self.rollback();
    }
}

#[cfg(test)]
mod tests;
