//! Segmented ownership for generated container stores. The managed value
//! consists of a payload, an owner word, and a final word for the free list.
use crate::{
    GrowthError, GrowthReport, Manager, PoolStore, Reservation, Spare, TrimManager, TrimOutcome,
};
use stm::{
    Policy, PoolOwner, SegmentedError,
    containers::{Context, Failure, Layout, Managed, Result, Storage},
    segmented::{NodeCells, header},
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
pub struct Management<
    'a,
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: usize,
>(&'a Pool<B, N, S, L, D>);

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
    type Management<'a> = Management<'a, B, N, S, L, D>;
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
        Management(&self.pool)
    }
}
impl<'a, B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: usize>
    Management<'a, B, N, S, L, D>
{
    #[allow(clippy::type_complexity)]
    pub fn reserve(
        &self,
        shortage: SegmentedError,
        manager: &mut Manager<B>,
    ) -> GrowthReport<Option<Reservation<'a, Pool<B, N, S, L, D>>>> {
        self.0.reserve(shortage, manager)
    }
    pub fn trim_manager<const R: usize, const W: usize>(
        &self,
        policy: Policy,
    ) -> core::result::Result<TrimManager<B, R, W>, GrowthError> {
        Pool::<B, N, S, L, D>::trim_manager(policy, S)
    }
    pub fn try_trim<const R: usize, const W: usize>(
        &self,
        manager: &mut TrimManager<B, R, W>,
        spare: Spare,
    ) -> GrowthReport<TrimOutcome> {
        self.0.try_trim(manager, spare)
    }
    pub fn try_reclaim(&self) -> core::result::Result<Option<TrimOutcome>, GrowthError> {
        self.0.try_reclaim()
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
