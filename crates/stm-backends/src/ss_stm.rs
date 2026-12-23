//! All successful hinted reads span the end of the prefetch pass. To extend
//! that snapshot, sample a new version first, then validate every old read.
//! A successful update serializes at its last lock acquisition: read/write
//! overlaps matched at CAS, and other reads still match during validation.

use crate::atomic::{self, Native, Observer};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Fault, Log, Read, Rebase, RebaseError};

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

pub struct Scratch<const R: usize, const W: usize> {
    log: Log<R, W, u32, u32>,
    hints: [(usize, u32); R],
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H: Observer> {
    hook: PhantomData<H>,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W>,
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
            log: Log::new(),
            hints: [(0, 0); R],
        }
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
    ) -> Result<Tx<'a, N, R, W, H>, Fault> {
        scratch.log.reset();
        Ok(Tx {
            hook: PhantomData,
            store,
            scratch,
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
        let log = &mut self.scratch.log;
        for (slot, saved) in log.sorted_write_metadata() {
            let word = &self.store.cells[slot].version;
            let old = if *saved == BLIND {
                atomic::load::<H>(word)
            } else {
                *saved
            };
            if old & LOCKED != 0 || atomic::cas::<H>(word, old, old | LOCKED).is_err() {
                return Err(Fault::Conflict(ConflictReason::WriteLock));
            }
            *saved = old;
            self.acquired += 1;
            old.checked_add(2).ok_or(Fault::VersionExhausted)?;
        }

        for read in log.reads() {
            // Each overlap was locked directly from its observed version.
            if log
                .writes()
                .binary_search_by_key(&read.slot, |w| w.slot)
                .is_err()
                && atomic::load::<H>(&self.store.cells[read.slot].version) != read.metadata
            {
                return Err(Fault::Conflict(ConflictReason::Validation));
            }
        }
        Ok(())
    }

    fn rollback(&mut self) {
        for write in self.scratch.log.writes().iter().take(self.acquired) {
            atomic::store::<H>(&self.store.cells[write.slot].version, write.metadata);
        }
        self.acquired = 0;
        self.scratch.log.reset();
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
        if !self.scratch.log.reads().is_empty() {
            return;
        }
        self.next = 0;
        self.end = 0;
        for &slot in slots.iter().take(R) {
            if let Some(cell) = self.store.cells.get(slot) {
                self.scratch.hints[self.end] = (slot, atomic::load::<H>(&cell.version));
                self.end += 1;
            }
        }
    }

    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
        let access = self.scratch.log.read(slot)?;
        let hint = if self.next < self.end && self.scratch.hints[self.next].0 == slot {
            self.next += 1;
            Some(self.scratch.hints[self.next - 1].1)
        } else {
            None
        };
        let observation = match access {
            Read::Pending(value) => return Ok(value),
            Read::Shared(observation) => observation,
        };
        let before = if let Some(version) = hint {
            version
        } else {
            // Unused hints belong to the old snapshot. Every previous
            // observation must span this new version load.
            self.next = self.end;
            let version = atomic::load::<H>(&cell.version);
            for read in observation.reads() {
                if atomic::load::<H>(&self.store.cells[read.slot].version) != read.metadata {
                    return Err(Fault::Conflict(ConflictReason::Read));
                }
            }
            version
        };
        let value = atomic::candidate::<H>(slot, &cell.value);
        if before & LOCKED != 0 || atomic::load::<H>(&cell.version) != before {
            return Err(Fault::Conflict(ConflictReason::Read));
        }
        observation.record(value, before)
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        // Once buffered, all later reads of this slot hit the pending write.
        // Resolve overlaps here so acquiring a lock needs no read-set scan.
        let log = &mut self.scratch.log;
        let expected = log
            .reads()
            .iter()
            .find(|read| read.slot == slot)
            .map_or(BLIND, |read| read.metadata);
        log.write(slot, value, expected)
    }

    fn commit(mut self) -> Result<(), Fault> {
        if self.scratch.log.writes().is_empty() {
            return Ok(());
        }
        if let Err(fault) = self.prepare() {
            self.rollback();
            return Err(fault);
        }
        // All indices and increments were checked before publication.
        let writes = self.scratch.log.writes();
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
