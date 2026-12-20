//! Fallible initialization of a single typed segmented pool.

mod growth;
pub use growth::*;

use crate::{InitError, Store};
use stm::{
    FreeList, PoolOwner, SegmentedPool,
    segmented::{Layout, NodeCells, Policy as Kind, SegmentedPolicy, header::*},
};
use stm_spi::{BeginError, SegmentedBackend, SegmentedStore};

pub struct PoolStore<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: u32,
    T = u32,
    M = FreeList,
> {
    store: Store<B, N, S>,
    budget: u64,
    pending: std::sync::Mutex<Option<growth::Pending<B::Cell>>>,
    node: std::marker::PhantomData<(T, M)>,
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

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: u32,
    T,
    M: SegmentedPolicy,
> PoolStore<B, N, S, L, D, T, M>
{
    // Header size and management bounds do not depend on the value type.
    // Preserve the original owner SPI for callers generic over an opaque T.
    fn scalar_layout() -> Layout {
        Layout::new(M::POLICY, S, L, D, 1).expect("validated pool shape")
    }

    fn installed_layout(&self) -> Option<Layout> {
        let extra = self
            .store
            .width
            .checked_sub(Self::scalar_layout().segment_words())?;
        let layout = Layout::new(M::POLICY, S, L, D, 1 + extra / L as usize)?;
        (layout.segment_words() == self.store.width).then_some(layout)
    }
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> PoolStore<B, N, S, L, D, T, M>
{
    const fn layout() -> Option<Layout> {
        let Some(layout) = Layout::new(M::POLICY, S, L, D, T::CELLS) else {
            return None;
        };
        let width = layout.segment_words();
        if N < layout.header_words()
            || width > (usize::MAX - N) / S
            || std::alloc::Layout::array::<B::Cell>(width).is_err()
            || std::alloc::Layout::array::<Vec<B::Cell>>(S).is_err()
        {
            return None;
        }
        Some(layout)
    }

    /// Store, table descriptors and the requested number of physical segments.
    /// Include any outstanding reservation in the segment count.
    pub const fn budget_for(published: usize) -> Option<u64> {
        let Some(layout) = Self::layout() else {
            return None;
        };
        if published > S || Self::growth_bounds().is_none() {
            return None;
        }
        let bytes = size_of::<Self>() as u128
            + (S * size_of::<Vec<B::Cell>>()) as u128
            + (layout.segment_words() * size_of::<B::Cell>()) as u128 * published as u128;
        if bytes > u64::MAX as u128 {
            return None;
        }
        Some(bytes as u64)
    }

    // List links may span the initial prefix. A staged segment ends in
    // zero, and any array or bitmap suffix is filled only at publication.
    fn allocate(
        width: usize,
        id: u32,
        initial_nodes: Option<u32>,
    ) -> Result<Vec<B::Cell>, InitError> {
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(width)
            .map_err(|_| InitError::Allocation)?;
        let stride = 1 + T::CELLS + D as usize;
        let first = id * L;
        let last = initial_nodes.unwrap_or(first + L);
        let step = match M::POLICY {
            Kind::FreeList => 1,
            Kind::WorkerFreeList(j) => j,
            _ => 0,
        };
        for index in 0..L {
            let number = first + index + 1;
            for j in 0..stride {
                let value = if step != 0 && j == stride - D as usize && number + step <= last {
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
                    let levels = Self::layout().ok_or(InitError::InvalidShape)?.levels();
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
        let table = store.table.get_mut().expect("new unpublished table");
        for id in 0..published {
            table
                .segments
                .push(Self::allocate(width, id as u32, Some(count))?);
        }
        Ok(Self {
            store,
            budget,
            pending: std::sync::Mutex::new(None),
            node: std::marker::PhantomData,
        })
    }
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: u32,
    T,
    M: SegmentedPolicy,
> SegmentedStore for PoolStore<B, N, S, L, D, T, M>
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
        self.store.begin(cx)
    }
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: u32,
    T,
    M: SegmentedPolicy,
> PoolOwner for PoolStore<B, N, S, L, D, T, M>
{
    type Pool = SegmentedPool<S, L, D, M, T>;
    fn owner_id(&self) -> usize {
        self.store.id
    }
    fn header_base(&self) -> usize {
        N - Self::scalar_layout().header_words()
    }
}
