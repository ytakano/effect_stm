//! Segmented ownership for generated container stores. The managed value
//! consists of a payload, an owner word, and a final word for the free list.
use crate::{GrowthRun, Host, Management, PoolStore, SizedManager};
use stm::{
    PoolOwner,
    containers::{Context, Factory, Failure, Layout, Managed, Result, Storage},
    segmented::{Grow, GrowthPolicy, NodeCells, UserReport, header},
};
use stm_spi::{BeginError, SegmentedBackend, SegmentedStore};

pub struct Payload<const D: usize>;
impl<const D: usize> NodeCells for Payload<D> {
    const CELLS: usize = D.saturating_add(2);
}
type Pool<B, const N: usize, const S: usize, const L: u32, const D: usize> =
    PoolStore<B, N, S, L, Payload<D>>;

/// N counts the prefix and management header. S segments hold L nodes each.
pub struct ContainerStore<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: usize,
> {
    pool: Pool<B, N, S, L, D>,
    layout: Layout,
    symbols: u64,
}
impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: usize>
    Factory<B, N, S, L, D> for Host
{
    type Store = ContainerStore<B, N, S, L, D>;
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: usize> Storage
    for ContainerStore<B, N, S, L, D>
{
    type Backend = B;
    type Tx<'a, const R: usize, const W: usize> =
        <Pool<B, N, S, L, D> as SegmentedStore>::Tx<'a, R, W>;
    fn layout(&self) -> Layout {
        self.layout
    }
    fn symbols(&self) -> u64 {
        self.symbols
    }
    fn owner_id(&self) -> Option<usize> {
        Some(self.pool.owner_id())
    }
    fn per_segment(&self) -> u32 {
        L
    }
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        cx: &'a mut Context<B, R, W>,
    ) -> Result<Self::Tx<'a, R, W>> {
        self.pool.begin(cx.scratch()).map_err(|e| match e {
            BeginError::Poisoned => Failure::Poisoned,
            BeginError::Fault(f) => f.into(),
        })
    }
}
impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: usize> Managed
    for ContainerStore<B, N, S, L, D>
{
    type Management<'a> = Management<'a, Pool<B, N, S, L, D>>;
    fn empty(layout: Layout, published: usize, budget: u64, symbols: u64) -> Result<Self> {
        if layout.prefix.checked_add(header::WORDS) != Some(N)
            || S.checked_mul(L as usize) != Some(layout.capacity)
            || D != layout.width
        {
            return Err(Failure::Invalid);
        }
        let pool = Pool::try_new([0; N], published, budget).map_err(|e| match e {
            crate::InitError::Allocation | crate::InitError::Budget => Failure::PoolExhausted,
            _ => Failure::Invalid,
        })?;
        Ok(Self {
            pool,
            layout,
            symbols,
        })
    }
    fn management(&self) -> Self::Management<'_> {
        stm::segmented::Managed::management(&self.pool)
    }
}
impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: usize> Grow
    for ContainerStore<B, N, S, L, D>
{
    type Manager<const R: usize, const W: usize> = SizedManager<B, R, W>;
    type Output<'a, U> = GrowthRun<'a, Pool<B, N, S, L, D>, U>;
    fn grow<'a, U: UserReport, const R: usize, const W: usize>(
        &'a self,
        request: impl FnMut() -> U,
        manager: &mut SizedManager<B, R, W>,
        growth: GrowthPolicy,
    ) -> Self::Output<'a, U> {
        self.pool.grow(request, manager, growth)
    }
}

impl<B: stm_spi::SegmentedRebase, const N: usize, const S: usize, const L: u32, const D: usize>
    stm::containers::Maintain for ContainerStore<B, N, S, L, D>
{
    fn rebase(&mut self) -> core::result::Result<(), stm::RebaseError> {
        self.pool.rebase()
    }
}
impl<B: stm_spi::SegmentedRebase, const N: usize, const S: usize, const L: u32, const D: usize>
    stm::containers::Resume for ContainerStore<B, N, S, L, D>
{
    type Right<'a> = crate::Resumed<'a, Pool<B, N, S, L, D>>;
    fn resume_growth(&mut self) -> core::result::Result<Option<Self::Right<'_>>, stm::RebaseError> {
        self.pool.resume_growth()
    }
}
