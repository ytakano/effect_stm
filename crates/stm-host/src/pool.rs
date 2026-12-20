//! Fallible initialization of a single typed segmented FreeList.

mod growth;
pub use growth::*;

use crate::{InitError, Store};
use stm::{
    FreeList, PoolOwner, SegmentedPool,
    segmented::{NodeCells, header::*},
};
use stm_spi::{BeginError, SegmentedBackend, SegmentedStore};

pub struct PoolStore<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: u32,
    T = u32,
> {
    store: Store<B, N, S>,
    budget: u64,
    pending: std::sync::Mutex<Option<growth::Pending<B::Cell>>>,
    node: std::marker::PhantomData<T>,
}

fn set_bytes(header: &mut [u32], slot: usize, bytes: u64) {
    header[slot] = bytes as u32;
    header[slot + 1] = (bytes >> 32) as u32;
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: u32, T: NodeCells>
    PoolStore<B, N, S, L, D, T>
{
    // All products and bounds were checked by try_new. Initial segments
    // may be linked upfront. A new segment ends in zero until publication.
    fn allocate(width: usize, id: u32, last: u32) -> Result<Vec<B::Cell>, InitError> {
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(width)
            .map_err(|_| InitError::Allocation)?;
        let stride = width / L as usize;
        for index in 0..L {
            let number = id * L + index + 1;
            for j in 0..stride {
                let value = if j == stride - D as usize && number < last {
                    number + 1
                } else {
                    0
                };
                cells.push(B::init_cell(value));
            }
        }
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
        if N < WORDS || L == 0 || !matches!(D, 1 | 2) || T::CELLS == 0 || published > S {
            return Err(bad);
        }
        u32::try_from(S)
            .ok()
            .and_then(|s| s.checked_mul(L))
            .filter(|&n| (1..=0x7fff_ffff).contains(&n))
            .ok_or(bad)?;
        let link = T::CELLS.checked_add(1).ok_or(bad)?;
        let stride = link.checked_add(D as usize).ok_or(bad)?;
        let width = usize::try_from(L)
            .ok()
            .and_then(|n| n.checked_mul(stride))
            .ok_or(bad)?;
        let bytes = width.checked_mul(size_of::<B::Cell>()).ok_or(bad)?;
        let used = S
            .checked_mul(size_of::<Vec<B::Cell>>())
            .and_then(|n| n.checked_add(size_of::<Self>()))
            .and_then(|n| n.checked_add(bytes.checked_mul(published)?))
            .and_then(|n| u64::try_from(n).ok())
            .ok_or(bad)?;
        if used > budget {
            return Err(InitError::Budget);
        }
        let count = published as u32 * L;
        let header = &mut initial[N - WORDS..];
        header.fill(0);
        header[HEAD] = u32::from(count != 0);
        header[FREE] = count;
        header[PUBLISHED] = published as u32;
        set_bytes(header, USED_BYTES, used);
        set_bytes(header, BUDGET, budget);
        let mut store = Store::<B, N, S>::try_new(initial, width, &[])?;
        let table = store.table.get_mut().expect("new unpublished table");
        for id in 0..published {
            table
                .segments
                .push(Self::allocate(width, id as u32, count)?);
        }
        Ok(Self {
            store,
            budget,
            pending: std::sync::Mutex::new(None),
            node: std::marker::PhantomData,
        })
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: u32, T>
    SegmentedStore for PoolStore<B, N, S, L, D, T>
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

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: u32, T> PoolOwner
    for PoolStore<B, N, S, L, D, T>
{
    type Pool = SegmentedPool<S, L, D, FreeList, T>;
    fn owner_id(&self) -> usize {
        self.store.id
    }
    fn header_base(&self) -> usize {
        N - WORDS
    }
}
