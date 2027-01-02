//! Host ownership and nonblocking table acquisition for segmented STM stores.
//! This low-level SPI accepts trusted slot numbers. Application transactions
//! should bind handles first and run verified code only.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), no_std)]
extern crate alloc;
#[cfg(all(feature = "std", not(test)))]
extern crate std;
#[cfg(not(target_has_atomic = "64"))]
compile_error!("effect-stm-alloc requires 64-bit atomic operations for the segment table");
use alloc::vec::Vec;
mod containers;
mod hosted;
pub mod logs;
mod pool;
#[cfg(feature = "pool-diagnostic")]
mod pool_diagnostic;
// The generated inherent worker impl must name the concrete storage type.
// The associated type of Factory alone cannot constrain its backend.
#[doc(hidden)]
pub use containers::ContainerStore as __ContainerStore;
pub use hosted::*;
use pool::PoolStore;
pub use pool::{PoolStorage, growth::*};
#[cfg(feature = "pool-diagnostic")]
pub use pool_diagnostic::{PoolTimestamps, take_pool_begin_failures, take_pool_timestamps};
use spi::{BindError, Handle, Store};

/// Low-level ownership SPI for independent backend tests and implementations.
/// No SPI object can be recovered from an application database.
pub mod spi {
    pub use super::pool::PoolStore;
    use super::{SegmentedBackend, Table};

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
    /// use stm_alloc::spi::Store;
    /// let mut db = Store::<Tl2, 1, 1>::try_new([0], 1, &[]).unwrap();
    /// let handle = db.fixed(0).unwrap();
    /// let exclusive = &mut db;
    /// exclusive.bind(handle).unwrap();
    /// ```
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct Handle<'a> {
        pub(super) owner: &'a usize,
        pub(super) slot: usize,
    }

    /// Fixed prefix of N cells and at most S separately allocated segments.
    pub struct Store<B: SegmentedBackend, const N: usize, const S: usize> {
        pub(super) id: usize,
        pub(super) width: usize,
        pub(super) fixed: B::Store<N>,
        pub(super) table: Table<B::Cell>,
    }
}

use atomic_refcell::{AtomicRef, AtomicRefCell};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use effect_stm_sync::{TryLockError, TryMutex as Mutex};
use stm_spi::{BeginError, ConflictReason, Fault, SegmentGuard, SegmentedBackend, SegmentedStore};

/// A host-side setup error, outside any STM attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitError {
    InvalidShape,
    Allocation,
    Budget,
    IdExhausted,
}

struct Descriptor<C> {
    cells: AtomicRefCell<Option<Vec<C>>>,
    // Counts users of the prefix ending here, not individual cell borrows.
    users: AtomicUsize,
}

struct Table<C> {
    owner: usize,
    width: usize,
    segments: Vec<Descriptor<C>>,
    empty_users: AtomicUsize,
    // The prefix is immutable for as long as a validated reader holds it.
    current: AtomicU64,
    // Only management requests serialize. Even failed candidates consume IDs.
    issued: Mutex<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Snapshot(u64);

impl Snapshot {
    fn new(generation: u32, published: usize) -> Self {
        Self((u64::from(generation) << 32) | published as u64)
    }

    fn published(self) -> usize {
        self.0 as u32 as usize
    }

    fn generation(self) -> u32 {
        (self.0 >> 32) as u32
    }
}

/// Upper bound for backends that pin the entire published prefix.
/// A 64-bit target uses up to 256 KiB for the two temporary arrays.
/// Fixed log backends do not use this table and have no such limit.
pub const MAX_PINNED_SEGMENTS: usize = 8192;

struct View<'a, C> {
    segments: &'a [Descriptor<C>],
    width: usize,
}

impl<C> SegmentGuard<C> for View<'_, C> {
    type Cell<'a>
        = AtomicRef<'a, C>
    where
        Self: 'a,
        C: 'a;

    fn cell(&self, offset: usize) -> Option<Self::Cell<'_>> {
        let cells = self.segments.get(offset / self.width)?.cells.borrow();
        AtomicRef::filter_map(cells, |v| v.as_ref()?.get(offset % self.width))
    }

    // Resolve all external dereferences before the first value is stored.
    // Keep the frame small for partially populated stores.
    #[inline(never)]
    fn with_segments<T>(&self, publish: impl FnOnce(&[&[C]], usize) -> T) -> Option<T> {
        match self.segments.len() {
            0 => Some(publish(&[], self.width)),
            1..=4 => self.pin::<4, T>(publish),
            5..=32 => self.pin::<32, T>(publish),
            33..=128 => self.pin::<128, T>(publish),
            129..=512 => self.pin::<512, T>(publish),
            513..=2048 => self.pin::<2048, T>(publish),
            2049..=MAX_PINNED_SEGMENTS => self.pin::<MAX_PINNED_SEGMENTS, T>(publish),
            _ => None,
        }
    }
}

impl<C> View<'_, C> {
    #[inline(never)]
    fn pin<const MAX: usize, T>(&self, publish: impl FnOnce(&[&[C]], usize) -> T) -> Option<T> {
        let n = self.segments.len();
        let mut pins = [const { None }; MAX];
        for (pin, segment) in pins.get_mut(..n)?.iter_mut().zip(self.segments) {
            *pin = Some(segment.cells.borrow());
        }
        let mut refs: [&[C]; MAX] = [&[]; MAX];
        for (slot, pin) in refs.iter_mut().zip(&pins[..n]) {
            *slot = pin.as_deref()?.as_deref()?;
        }
        Some(publish(&refs[..n], self.width))
    }
}

/// Pins a snapshot through all backend cleanup, including implicit abort.
pub struct Guard<'a, C> {
    view: View<'a, C>,
    users: &'a AtomicUsize,
    snapshot: Snapshot,
    exclusive: bool,
}

impl<C> SegmentGuard<C> for Guard<'_, C> {
    type Cell<'a>
        = AtomicRef<'a, C>
    where
        Self: 'a,
        C: 'a;

    fn cell(&self, offset: usize) -> Option<Self::Cell<'_>> {
        self.view.cell(offset)
    }

    fn with_segments<T>(&self, publish: impl FnOnce(&[&[C]], usize) -> T) -> Option<T> {
        self.view.with_segments(publish)
    }
}

impl<C> Drop for Guard<'_, C> {
    fn drop(&mut self) {
        if self.exclusive {
            self.users.store(0, SeqCst);
        } else {
            self.users.fetch_sub(1, SeqCst);
        }
    }
}

const BUSY: BeginError = BeginError::Fault(Fault::Conflict(ConflictReason::Begin));

impl<C> Table<C> {
    fn current(&self) -> Snapshot {
        Snapshot(self.current.load(SeqCst))
    }

    fn view(&self, published: usize) -> View<'_, C> {
        View {
            segments: &self.segments[..published],
            width: self.width,
        }
    }

    fn acquire(&self, exclusive: bool) -> Result<Guard<'_, C>, BeginError> {
        if self.issued.is_poisoned() {
            return Err(BeginError::Poisoned);
        }
        self.register(self.current(), exclusive)
    }

    fn register(&self, snapshot: Snapshot, exclusive: bool) -> Result<Guard<'_, C>, BeginError> {
        let published = snapshot.published();
        let view = self.view(published);
        let users = view.segments.last().map_or(&self.empty_users, |d| &d.users);
        // Reserve MAX for the raw Store's exclusive API. Pool management
        // never claims that sentinel and never waits for this CAS.
        let (old, new) = if exclusive {
            (0, usize::MAX)
        } else {
            let n = users.load(SeqCst);
            if n >= usize::MAX - 1 {
                return Err(BUSY);
            }
            (n, n + 1)
        };
        users
            .compare_exchange(old, new, SeqCst, SeqCst)
            .map_err(|_| BUSY)?;
        let guard = Guard {
            view,
            users,
            snapshot,
            exclusive,
        };
        // No descriptor contents may be accessed before this second load.
        // A late registration after retirement fails even after K is reused.
        if self.current() != snapshot {
            return Err(BUSY);
        }
        Ok(guard)
    }
}

fn begin_error(err: TryLockError) -> BeginError {
    match err {
        TryLockError::WouldBlock => BeginError::Fault(Fault::Conflict(ConflictReason::Begin)),
        TryLockError::Poisoned => BeginError::Poisoned,
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize> Store<B, N, S> {
    /// Initialize an already-published contiguous prefix of segments.
    /// Width is measured in cells. All allocation happens before sharing.
    pub fn try_new(fixed: [u32; N], width: usize, initial: &[&[u32]]) -> Result<Self, InitError> {
        if width == 0
            || S == 0
            || (B::NEEDS_PINNED_SEGMENTS && S > MAX_PINNED_SEGMENTS)
            || core::alloc::Layout::array::<B::Cell>(width).is_err()
            || initial.len() > u32::MAX as usize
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
            segments.push(Descriptor {
                cells: AtomicRefCell::new(Some(cells)),
                users: AtomicUsize::new(0),
            });
        }
        segments.resize_with(S, || Descriptor {
            cells: AtomicRefCell::new(None),
            users: AtomicUsize::new(0),
        });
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
            table: Table {
                owner: id,
                width,
                segments,
                current: AtomicU64::new(Snapshot::new(0, initial.len()).0),
                empty_users: AtomicUsize::new(0),
                issued: Mutex::new(0),
            },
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
        let guard = self.table.acquire(true)?;
        B::begin_with_segments(&self.fixed, scratch, guard).map_err(BeginError::Fault)
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize> SegmentedStore for Store<B, N, S> {
    type Backend = B;
    type Tx<'a, const R: usize, const W: usize> = B::SegmentTx<'a, N, R, W, Guard<'a, B::Cell>>;

    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        scratch: &'a mut B::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError> {
        let guard = self.table.acquire(false)?;
        B::begin_with_segments(&self.fixed, scratch, guard).map_err(BeginError::Fault)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stm_backends::GlobalLock;
    use stm_spi::Backend;

    #[test]
    fn pinned_slices_cover_only_published_segments() {
        for n in [0, 1, 4, 5, 32, 33] {
            let data = [&[1, 2][..]; 33];
            let db = Store::<GlobalLock, 1, 33>::try_new([0], 2, &data[..n]).unwrap();
            let guard = db.table.acquire(false).unwrap();
            assert_eq!(
                guard.with_segments(|pages, width| {
                    assert_eq!((pages.len(), width), (n, 2));
                    for (i, page) in pages.iter().enumerate() {
                        for (j, cell) in page.iter().enumerate() {
                            assert!(core::ptr::eq(cell, &*guard.cell(i * width + j).unwrap()));
                        }
                    }
                    n
                }),
                Some(n)
            );
            drop(guard);
            assert!(db.table.acquire(true).is_ok());
        }
    }

    #[test]
    fn publication_stack_follows_the_live_prefix_and_is_bounded_at_setup() {
        use stm_backends::Growing;
        type Dynamic = Growing<crate::logs::Blocks>;
        let initial = [&[1][..]; 33];
        let db = Store::<GlobalLock, 1, 131072>::try_new([0], 1, &initial).unwrap();
        let guard: Guard<'_, _> = db.table.acquire(false).unwrap();
        assert_eq!(guard.with_segments(|s, _| s.len()), Some(33));
        assert!(matches!(
            Store::<Dynamic, 1, { MAX_PINNED_SEGMENTS + 1 }>::try_new([0], 1, &[]),
            Err(InitError::InvalidShape)
        ));
        let db = Store::<Dynamic, 1, MAX_PINNED_SEGMENTS>::try_new([0], 1, &initial).unwrap();
        assert_eq!(
            db.table
                .acquire(false)
                .unwrap()
                .with_segments(|s, _| s.len()),
            Some(33)
        );
    }

    #[test]
    fn a_poisoned_table_stops_both_entry_paths() {
        let db = Store::<GlobalLock, 1, 1>::try_new([0], 1, &[]).unwrap();
        let mut cx = GlobalLock::scratch::<0, 0>();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            db.table
                .issued
                .try_with(|_| panic!("poison the table"))
                .unwrap();
        }));
        assert!(result.is_err());
        assert_eq!(db.begin(&mut cx).err(), Some(BeginError::Poisoned));
        assert_eq!(
            db.begin_exclusive(&mut cx).err(),
            Some(BeginError::Poisoned)
        );
    }
}
