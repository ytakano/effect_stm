//! Global lock backend (`global-try`).

use crate::atomic::{self, Native, Observer};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Fault, Log, Read};

/// Takes the store lock with one strong CAS, returning a conflict if busy.
/// The holder sees a stable snapshot plus its own buffered writes, so even
/// aborted attempts need no version checks. Successful attempts serialize
/// immediately before unlocking, after publishing the entire write set.
pub struct GlobalLock;

impl GlobalLock {
    /// Byte offsets of a private counter and its optional per-cell lock.
    /// The single shared lock intentionally remains shared by all workers.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            (
                core::mem::offset_of!(Store<N>, cells) + slot * size_of::<AtomicU32>(),
                None,
            )
        })
    }
}

#[cfg(feature = "test-hooks")]
pub struct Global<H>(PhantomData<H>);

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

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H: Observer = Native> {
    hook: PhantomData<H>,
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
        Tx::begin(store, scratch)
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer> Backend for Global<H> {
    const ID: &'static str = GlobalLock::ID;
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        GlobalLock::init(initial)
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        GlobalLock::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W> {
        GlobalLock::scratch()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
    ) -> Result<Tx<'a, N, R, W, H>, Fault> {
        Tx::begin(store, scratch)
    }
}

impl<'a, H: Observer, const N: usize, const R: usize, const W: usize> Tx<'a, N, R, W, H> {
    #[inline]
    fn begin(store: &'a Store<N>, scratch: &'a mut Scratch<R, W>) -> Result<Self, Fault> {
        // A forgotten SPI guard may have left entries for a different store.
        scratch.log.reset();
        atomic::cas::<H>(&store.lock, 0, 1).map_err(|_| Fault::Conflict(ConflictReason::Begin))?;
        #[cfg(test)]
        {
            scratch.acquisitions = scratch.acquisitions.saturating_add(1);
        }
        Ok(Tx {
            hook: PhantomData,
            store,
            scratch,
            active: true,
        })
    }

    fn release(&mut self) {
        if self.active {
            self.active = false;
            atomic::store::<H>(&self.store.lock, 0);
            self.scratch.log.reset();
            #[cfg(test)]
            {
                self.scratch.releases = self.scratch.releases.saturating_add(1);
            }
        }
    }
}

impl<H: Observer, const N: usize, const R: usize, const W: usize> Drop for Tx<'_, N, R, W, H> {
    fn drop(&mut self) {
        self.release();
    }
}

impl<H: Observer, const N: usize, const R: usize, const W: usize> Attempt for Tx<'_, N, R, W, H> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
        match self.scratch.log.read(slot)? {
            Read::Pending(value) => Ok(value),
            Read::Shared(observation) => observation.record(atomic::candidate::<H>(slot, cell), ()),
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
            atomic::store::<H>(&self.store.cells[entry.slot], entry.value);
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
