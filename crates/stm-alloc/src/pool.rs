//! Fallible initialization of a single typed segmented pool.

use alloc::vec::Vec;
pub(crate) mod growth;
pub use growth::*;

use crate::{Descriptor, InitError, Snapshot, Store};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use effect_stm_sync::{TryLockError, TryMutex as Mutex};
use stm::{
    FreeList, PoolOwner,
    segmented::{Layout, NodeCells, Policy as Kind, SegmentedPolicy, SegmentedPool, header::*},
};
use stm_spi::{Attempt, BeginError, SegmentedBackend, SegmentedStore};

pub struct PoolStore<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T = u32,
    M = FreeList,
> {
    store: Store<B, N, S>,
    budget: u64,
    history: Mutex<Vec<Vec<u32>>>,
    high_water: AtomicUsize,
    retiring: AtomicBool,
    pending: Mutex<Option<growth::Pending<B::Cell>>>,
    node: core::marker::PhantomData<(T, M)>,
}

/// Snapshot taken under management serialization. This does not read the STM header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolStorage {
    pub published: usize,
    pub high_water: usize,
    pub retiring_bytes: u64,
}

#[derive(Clone, Copy)]
struct Charges {
    used: u64,
    segment: u64,
    reservation: u64,
}

fn lock_error(err: TryLockError) -> GrowthError {
    match err {
        TryLockError::Poisoned => GrowthError::Poisoned,
        TryLockError::WouldBlock => GrowthError::InProgress,
    }
}

fn zeroes(len: usize) -> Result<Vec<u32>, GrowthError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(len)
        .map_err(|_| GrowthError::Allocation)?;
    values.resize(len, 0);
    Ok(values)
}

fn set_bytes(header: &mut [u32], slot: usize, bytes: u64) {
    header[slot] = bytes as u32;
    header[slot + 1] = (bytes >> 32) as u32;
}

fn low_bits(bits: u64) -> u32 {
    if bits >= 32 {
        u32::MAX
    } else {
        (1u32 << bits) - 1
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy>
    PoolStore<B, N, S, L, T, M>
{
    // Layout::array bounds each individual allocation. Use u128 for
    // the aggregate, including a possible first publication at high water.
    const fn charges(width: usize, high: usize, k: usize) -> Option<Charges> {
        if k > high || high > S {
            return None;
        }
        let base = size_of::<Self>() as u128
            + S as u128 * (size_of::<Descriptor<B::Cell>>() + size_of::<Vec<u32>>()) as u128;
        let segment = width as u128 * size_of::<B::Cell>() as u128;
        let history = L as u128 * size_of::<u32>() as u128;
        let used = base + high as u128 * history + k as u128 * segment;
        let reservation = segment + if k == high { history } else { 0 };
        if used > u64::MAX as u128 || reservation > u64::MAX as u128 {
            return None;
        }
        Some(Charges {
            used: used as u64,
            segment: segment as u64,
            reservation: reservation as u64,
        })
    }

    fn begin_pinned<'a, const R: usize, const W: usize>(
        &'a self,
        cx: &'a mut B::Scratch<R, W>,
        guard: crate::Guard<'a, B::Cell, S>,
    ) -> Result<<Self as SegmentedStore>::Tx<'a, R, W>, BeginError> {
        let generation = guard.snapshot.generation();
        let mut tx =
            B::begin_with_segments(&self.store.fixed, cx, guard).map_err(BeginError::Fault)?;
        // The STM read also participates in subsequent validation. Between
        // commit and table installation an old view cannot start a new body.
        let error = match tx.read(self.header_base() + TABLE_GENERATION) {
            Ok(observed) if observed == generation => return Ok(tx),
            Ok(_) => crate::BUSY,
            Err(fault) => BeginError::Fault(fault),
        };
        tx.abort();
        Err(error)
    }

    pub fn storage_info(&self) -> Result<PoolStorage, GrowthError> {
        let _management = self.store.table.issued.try_lock().map_err(lock_error)?;
        Ok(PoolStorage {
            published: self.store.table.current().published(),
            high_water: self.high_water.load(SeqCst),
            retiring_bytes: if self.retiring.load(SeqCst) {
                (self.store.width * size_of::<B::Cell>()) as u64
            } else {
                0
            },
        })
    }

    /// Recover a stopped image with random access for container cursors.
    /// Reuse the history table and release one segment at a time. No space
    /// is allocated for unpublished segments or a flattened copy.
    pub(crate) fn into_pages(self) -> Result<([u32; N], Vec<Vec<u32>>), GrowthError> {
        let table = self.store.table;
        if table.issued.is_poisoned() || self.pending.is_poisoned() {
            return Err(GrowthError::Poisoned);
        }
        let prefix = B::into_values(self.store.fixed);
        let header = &prefix[N - Self::scalar_layout().header_words()..];
        if header[RESERVED] != 0 {
            return Err(GrowthError::InProgress);
        }
        let published = table.current().published();
        let mut pages = self
            .history
            .into_inner()
            .map_err(|_| GrowthError::Poisoned)?;
        if published != header[PUBLISHED] as usize || published > pages.len() {
            return Err(GrowthError::Mismatch);
        }
        pages.truncate(published);
        for (page, descriptor) in pages.iter_mut().zip(table.segments) {
            let cells = descriptor.cells.into_inner().ok_or(GrowthError::Mismatch)?;
            page.clear();
            page.try_reserve_exact(cells.len())
                .map_err(|_| GrowthError::Allocation)?;
            page.extend(cells.into_iter().map(B::into_value));
        }
        Ok((prefix, pages))
    }

    /// Last saved generation, not the current generation of a published node.
    #[cfg(feature = "test-hooks")]
    pub fn saved_generation(&self, id: usize, offset: usize) -> Option<u32> {
        let _table = self.store.table.issued.try_lock().ok()?;
        self.history.try_lock().ok()?.get(id)?.get(offset).copied()
    }

    #[cfg(feature = "test-hooks")]
    pub fn segment_address(&self, id: usize) -> Option<usize> {
        let table = &self.store.table;
        let guard = table.acquire(false).ok()?;
        Some(
            guard
                .view
                .segments
                .get(id)?
                .cells
                .borrow()
                .as_ref()?
                .as_ptr()
                .addr(),
        )
    }

    // Header size and management bounds do not depend on the value type.
    // Preserve the original owner SPI for callers generic over an opaque T.
    fn scalar_layout() -> Layout {
        Layout::new(M::POLICY, S, L, 1).expect("validated pool shape")
    }

    fn installed_layout(&self) -> Option<Layout> {
        let extra = self
            .store
            .width
            .checked_sub(Self::scalar_layout().segment_words())?;
        let layout = Layout::new(M::POLICY, S, L, 1 + extra / L as usize)?;
        (layout.segment_words() == self.store.width).then_some(layout)
    }
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> PoolStore<B, N, S, L, T, M>
{
    const fn layout() -> Option<Layout> {
        let Some(layout) = Layout::new(M::POLICY, S, L, T::CELLS) else {
            return None;
        };
        let width = layout.segment_words();
        if N < layout.header_words()
            || width > (usize::MAX - N) / S
            || core::alloc::Layout::array::<B::Cell>(width).is_err()
            || core::alloc::Layout::array::<Descriptor<B::Cell>>(S).is_err()
            || core::alloc::Layout::array::<Vec<u32>>(S).is_err()
            || core::alloc::Layout::array::<u32>(L as usize).is_err()
        {
            return None;
        }
        Some(layout)
    }

    /// Budget for a newly created store with this many published segments.
    pub const fn budget_for(published: usize) -> Option<u64> {
        Self::budget_for_state(published, published, false)
    }

    /// Include generations for every previously published segment, and
    /// optionally the next reservation. Add any retiring segment separately.
    pub const fn budget_for_state(
        high_water: usize,
        published: usize,
        reserved: bool,
    ) -> Option<u64> {
        let Some(layout) = Self::layout() else {
            return None;
        };
        if Self::growth_bounds().is_none() || (reserved && published >= S) {
            return None;
        }
        let Some(cost) = Self::charges(layout.segment_words(), high_water, published) else {
            return None;
        };
        if reserved {
            cost.used.checked_add(cost.reservation)
        } else {
            Some(cost.used)
        }
    }

    // List links may span the initial prefix. A staged segment ends in
    // zero, and any array or bitmap suffix is filled only at publication.
    fn allocate(
        width: usize,
        id: u32,
        initial_nodes: Option<u32>,
        restore: Option<&Self>,
    ) -> Result<Vec<B::Cell>, GrowthError> {
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(width)
            .map_err(|_| GrowthError::Allocation)?;
        let stride = 1 + T::CELLS;
        let first = id * L;
        let last = initial_nodes.unwrap_or(first + L);
        let step = match M::POLICY {
            Kind::FreeList => 1,
            Kind::WorkerFreeList(j) => j,
            _ => 0,
        };
        // The reservation keeps this history stable. Release the lock
        // before initializing cells, including on a partially filled chunk.
        let mut saved = [0; 32];
        let max_generation = u32::MAX >> ((S as u32 * L).ilog2() + 1);
        for index in 0..L {
            let within = index as usize % saved.len();
            if within == 0
                && let Some(owner) = restore
            {
                let history = owner.history.try_lock().map_err(lock_error)?;
                let slot = history
                    .get(id as usize)
                    .filter(|s| s.len() == L as usize)
                    .ok_or(GrowthError::Mismatch)?;
                let chunk = &slot[index as usize..];
                let len = chunk.len().min(saved.len());
                saved[..len].copy_from_slice(&chunk[..len]);
            }
            if saved[within] > max_generation {
                return Err(GrowthError::Mismatch);
            }
            let number = first + index + 1;
            for j in 0..stride {
                let value = if j == 0 {
                    saved[within] << 1
                } else if step != 0 && j == T::CELLS && number + step <= last {
                    number + step
                } else {
                    0
                };
                cells.push(B::init_cell(value));
            }
        }
        if let Some(count) = initial_nodes {
            match M::POLICY {
                Kind::Indexed => {
                    for t in first..first + L {
                        cells.push(B::init_cell(count - t));
                    }
                }
                Kind::Bitmap | Kind::HierarchicalBitmap => {
                    let levels = Self::layout().ok_or(GrowthError::Mismatch)?.levels();
                    for d in 0..levels {
                        let span = 1u64 << (5 * d);
                        let start = u64::from(first).div_ceil(span * 32);
                        let end = u64::from(first + L).div_ceil(span * 32);
                        let bits = u64::from(count).div_ceil(span);
                        for q in start..end {
                            cells.push(B::init_cell(low_bits(bits - 32 * q)));
                        }
                        let reserved = u64::from(L).div_ceil(span * 32);
                        for _ in end - start..reserved {
                            cells.push(B::init_cell(0));
                        }
                    }
                }
                _ => {}
            }
        }
        cells.resize_with(width, || B::init_cell(0));
        Ok(cells)
    }

    /// N includes the header. The caller's ordinary cells precede it.
    /// The byte limit includes the store, table and all initial segments.
    pub fn try_new(
        mut initial: [u32; N],
        published: usize,
        budget: u64,
    ) -> Result<Self, InitError> {
        let bad = InitError::InvalidShape;
        let layout = Self::layout().ok_or(bad)?;
        let width = layout.segment_words();
        let used = Self::budget_for(published).ok_or(bad)?;
        if used > budget {
            return Err(InitError::Budget);
        }
        let count = published as u32 * L;
        let header = &mut initial[N - layout.header_words()..];
        header.fill(0);
        let lists = match M::POLICY {
            Kind::FreeList => 1,
            Kind::WorkerFreeList(j) => j,
            _ => 0,
        };
        for list in 0..lists.min(count) {
            header[layout.head(0, list).ok_or(bad)?] = list + 1;
        }
        header[FREE] = count;
        header[PUBLISHED] = published as u32;
        set_bytes(header, USED_BYTES, used);
        set_bytes(header, BUDGET, budget);
        let mut store = Store::<B, N, S>::try_new(initial, width, &[])?;
        let table = &mut store.table;
        *table.current.get_mut() = Snapshot::new(0, published).0;
        let mut history = Vec::new();
        history
            .try_reserve_exact(S)
            .map_err(|_| InitError::Allocation)?;
        for id in 0..published {
            history.push(zeroes(L as usize).map_err(|_| InitError::Allocation)?);
            *table.segments[id].cells.get_mut() = Some(
                Self::allocate(width, id as u32, Some(count), None)
                    .map_err(|_| InitError::Allocation)?,
            );
        }
        Ok(Self {
            store,
            budget,
            history: Mutex::new(history),
            high_water: AtomicUsize::new(published),
            retiring: AtomicBool::new(false),
            pending: Mutex::new(None),
            node: core::marker::PhantomData,
        })
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy>
    SegmentedStore for PoolStore<B, N, S, L, T, M>
{
    type Backend = B;
    type Tx<'a, const R: usize, const W: usize>
        = <Store<B, N, S> as SegmentedStore>::Tx<'a, R, W>
    where
        Self: 'a;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        cx: &'a mut B::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError> {
        let guard = self.store.table.acquire(false);
        #[cfg(feature = "pool-diagnostic")]
        if matches!(guard, Err(crate::BUSY)) {
            crate::pool_diagnostic::failed_begin();
        }
        let guard = guard?;
        self.begin_pinned(cx, guard)
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy>
    PoolOwner for PoolStore<B, N, S, L, T, M>
{
    type Pool = SegmentedPool<S, L, M, T>;
    fn owner_id(&self) -> usize {
        self.store.id
    }
    fn header_base(&self) -> usize {
        N - Self::scalar_layout().header_words()
    }
}
