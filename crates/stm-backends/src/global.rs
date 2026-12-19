//! Global lock backend (`global-try`).

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use stm_spi::{Attempt, Backend, ConflictReason, Fault, Log, Read};

/// Takes the store lock with one strong CAS, returning a conflict if busy.
/// The holder sees a stable snapshot plus its own buffered writes, so even
/// aborted attempts need no version checks. Successful attempts serialize
/// immediately before unlocking, after publishing the entire write set.
pub struct GlobalLock;

pub struct Store<const N: usize> {
    lock: AtomicU32,
    cells: [AtomicU32; N],
}

pub struct Scratch<const R: usize, const W: usize> {
    log: Log<R, W>,
    #[cfg(test)]
    acquisitions: usize,
    #[cfg(test)]
    releases: usize,
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize> {
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W>,
    active: bool,
}

impl Backend for GlobalLock {
    const ID: &'static str = "global-try";
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            lock: AtomicU32::new(0),
            cells: initial.map(AtomicU32::new),
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(AtomicU32::into_inner)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W> {
        Scratch {
            log: Log::new(),
            #[cfg(test)]
            acquisitions: 0,
            #[cfg(test)]
            releases: 0,
        }
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
    ) -> Result<Tx<'a, N, R, W>, Fault> {
        // A forgotten SPI guard may have left entries for a different store.
        scratch.log.reset();
        store
            .lock
            .compare_exchange(0, 1, SeqCst, SeqCst)
            .map_err(|_| Fault::Conflict(ConflictReason::Begin))?;
        #[cfg(test)]
        {
            scratch.acquisitions = scratch.acquisitions.saturating_add(1);
        }
        Ok(Tx {
            store,
            scratch,
            active: true,
        })
    }
}

impl<const N: usize, const R: usize, const W: usize> Tx<'_, N, R, W> {
    fn release(&mut self) {
        if self.active {
            self.active = false;
            self.store.lock.store(0, SeqCst);
            self.scratch.log.reset();
            #[cfg(test)]
            {
                self.scratch.releases = self.scratch.releases.saturating_add(1);
            }
        }
    }
}

impl<const N: usize, const R: usize, const W: usize> Drop for Tx<'_, N, R, W> {
    fn drop(&mut self) {
        self.release();
    }
}

impl<const N: usize, const R: usize, const W: usize> Attempt for Tx<'_, N, R, W> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
        match self.scratch.log.read(slot)? {
            Read::Pending(value) => Ok(value),
            Read::Shared(observation) => observation.record(cell.load(SeqCst), ()),
        }
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        self.scratch.log.write(slot, value, ())
    }

    fn commit(mut self) -> Result<(), Fault> {
        // Only write() populates the private log after begin() resets it.
        // Every slot is already in bounds for this same, fixed-size store.
        for entry in self.scratch.log.writes() {
            self.store.cells[entry.slot].store(entry.value, SeqCst);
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
