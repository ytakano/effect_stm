//! Host ownership and nonblocking table acquisition for segmented STM stores.
//! This low-level SPI accepts trusted slot numbers. Application transactions
//! should bind handles first and run verified code only.

#![forbid(unsafe_code)]
mod pool;
pub use pool::*;

use std::sync::{
    RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use stm_spi::{BeginError, ConflictReason, Fault, SegmentGuard, SegmentedBackend, SegmentedStore};

/// A host-side setup error, outside any STM attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitError {
    InvalidShape,
    Allocation,
    Budget,
    IdExhausted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BindError {
    ForeignStore,
    OutOfBounds,
}

/// An opaque address borrowed from a live store. Even a fixed-prefix
/// address prevents exclusive maintenance while the handle is in use.
///
/// ```compile_fail,E0502
/// use stm_backends::Tl2;
/// use stm_host::Store;
/// let mut db = Store::<Tl2, 1, 1>::try_new([0], 1, &[]).unwrap();
/// let handle = db.fixed(0).unwrap();
/// let exclusive = &mut db;
/// exclusive.bind(handle).unwrap();
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Handle<'a> {
    owner: &'a usize,
    slot: usize,
}

struct Table<C> {
    owner: usize,
    width: usize,
    // Reserve all descriptors once. Only the exclusive pool owner can
    // detach a trailing segment, and it releases the buffer outside the lock.
    segments: Vec<Vec<C>>,
}

/// Fixed prefix of N cells and at most S separately allocated segments.
pub struct Store<B: SegmentedBackend, const N: usize, const S: usize> {
    id: usize,
    width: usize,
    fixed: B::Store<N>,
    table: RwLock<Table<B::Cell>>,
}

enum Borrow<'a, C> {
    Shared(RwLockReadGuard<'a, Table<C>>),
    Exclusive(RwLockWriteGuard<'a, Table<C>>),
}

/// Keeps the table borrowed until the backend has finished with its cells.
pub struct Guard<'a, C>(Borrow<'a, C>);

impl<C> SegmentGuard<C> for Guard<'_, C> {
    fn cell(&self, offset: usize) -> Option<&C> {
        let table: &Table<C> = match &self.0 {
            Borrow::Shared(t) => t,
            Borrow::Exclusive(t) => t,
        };
        table.get(offset)
    }
}

// The publishing operation keeps the exclusive guard across STM cleanup.
impl<C> SegmentGuard<C> for &Table<C> {
    fn cell(&self, offset: usize) -> Option<&C> {
        self.get(offset)
    }
}

impl<C> Table<C> {
    fn get(&self, offset: usize) -> Option<&C> {
        self.segments
            .get(offset / self.width)?
            .get(offset % self.width)
    }
}

fn begin_error<T>(err: TryLockError<T>) -> BeginError {
    match err {
        TryLockError::WouldBlock => BeginError::Fault(Fault::Conflict(ConflictReason::Begin)),
        TryLockError::Poisoned(_) => BeginError::Poisoned,
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize> Store<B, N, S> {
    /// Initialize an already-published contiguous prefix of segments.
    /// Width is measured in cells. All allocation happens before sharing.
    pub fn try_new(fixed: [u32; N], width: usize, initial: &[&[u32]]) -> Result<Self, InitError> {
        if width == 0
            || S == 0
            || std::alloc::Layout::array::<B::Cell>(width).is_err()
            || initial.len() > S
            || width
                .checked_mul(S)
                .and_then(|n| n.checked_add(N))
                .is_none()
            || initial.iter().any(|values| values.len() != width)
        {
            return Err(InitError::InvalidShape);
        }
        let mut segments = Vec::new();
        segments
            .try_reserve_exact(S)
            .map_err(|_| InitError::Allocation)?;
        for values in initial {
            let mut cells = Vec::new();
            cells
                .try_reserve_exact(width)
                .map_err(|_| InitError::Allocation)?;
            cells.extend(values.iter().copied().map(B::init_cell));
            segments.push(cells);
        }
        // A single process-wide namespace across all shapes and backends.
        // Only construction can retry ID issuance, never a start or commit.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT
            .try_update(SeqCst, SeqCst, |old| old.checked_add(1))
            .map_err(|_| InitError::IdExhausted)?;
        Ok(Self {
            id,
            width,
            fixed: B::init(fixed),
            table: RwLock::new(Table {
                owner: id,
                width,
                segments,
            }),
        })
    }

    pub fn fixed(&self, index: usize) -> Result<Handle<'_>, BindError> {
        if index >= N {
            return Err(BindError::OutOfBounds);
        }
        Ok(Handle {
            owner: &self.id,
            slot: index,
        })
    }

    /// Check the logical shape only. Publication is checked by the live
    /// attempt on every access, including a write with no preceding read.
    pub fn segment(&self, id: usize, offset: usize) -> Result<Handle<'_>, BindError> {
        if id >= S || offset >= self.width {
            return Err(BindError::OutOfBounds);
        }
        // The full capacity was checked in try_new.
        Ok(Handle {
            owner: &self.id,
            slot: N + id * self.width + offset,
        })
    }

    /// Convert a handle to a slot local to this store only.
    pub fn bind(&self, handle: Handle<'_>) -> Result<usize, BindError> {
        if *handle.owner != self.id {
            return Err(BindError::ForeignStore);
        }
        Ok(handle.slot)
    }

    /// Exclusive table acquisition for trusted management attempts.
    pub fn begin_exclusive<'a, const R: usize, const W: usize>(
        &'a self,
        scratch: &'a mut B::Scratch<R, W>,
    ) -> Result<<Self as SegmentedStore>::Tx<'a, R, W>, BeginError> {
        let table = self.table.try_write().map_err(begin_error)?;
        B::begin_with_segments(&self.fixed, scratch, Guard(Borrow::Exclusive(table)))
            .map_err(BeginError::Fault)
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize> SegmentedStore for Store<B, N, S> {
    type Backend = B;
    type Tx<'a, const R: usize, const W: usize> = B::SegmentTx<'a, N, R, W, Guard<'a, B::Cell>>;

    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        scratch: &'a mut B::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError> {
        let table = self.table.try_read().map_err(begin_error)?;
        B::begin_with_segments(&self.fixed, scratch, Guard(Borrow::Shared(table)))
            .map_err(BeginError::Fault)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stm_backends::GlobalLock;
    use stm_spi::Backend;

    #[test]
    fn a_poisoned_table_stops_both_entry_paths() {
        let db = Store::<GlobalLock, 1, 1>::try_new([0], 1, &[]).unwrap();
        let mut cx = GlobalLock::scratch::<0, 0>();
        let result = std::panic::catch_unwind(|| {
            let _guard = db.table.try_write().unwrap();
            panic!("poison the table");
        });
        assert!(result.is_err());
        assert_eq!(db.begin(&mut cx).err(), Some(BeginError::Poisoned));
        assert_eq!(
            db.begin_exclusive(&mut cx).err(),
            Some(BeginError::Poisoned)
        );
    }
}
