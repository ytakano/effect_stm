//! Segmented ownership for generated container stores. The managed value
//! consists of a payload, an owner word, and a final word for the free list.
use crate::{
    GrowthError, GrowthRun, GrowthStatus, Host, InitError, Management, ManagementBounds, PoolStore,
    SizedManager,
};
use alloc::vec::Vec;
use stm::{
    Notify, PoolOwner,
    containers::{Context, Factory, Failure, Image, Layout, Managed, Result, Shared, Storage},
    segmented::{
        Grow, GrowthPolicy, GrowthStep, NodeCells, UserReport, WaitGrow, WaitGrowStep, WaitManage,
        WaitResume, header,
    },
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
        Self::build(layout, [0; N], published, budget, symbols).map_err(|e| match e {
            InitError::Allocation | InitError::Budget => Failure::PoolExhausted,
            _ => Failure::Invalid,
        })
    }
    fn management(&self) -> Self::Management<'_> {
        stm::segmented::Managed::management(&self.pool)
    }
}

pub struct Recovered<const N: usize> {
    prefix: [u32; N],
    pages: Vec<Vec<u32>>,
    width: usize,
}
impl<const N: usize> Image for Recovered<N> {
    fn words(&self, slot: usize, count: usize) -> &[u32] {
        if slot < N {
            return &self.prefix[slot..slot + count];
        }
        let offset = slot - N;
        let start = offset % self.width;
        &self.pages[offset / self.width][start..start + count]
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: usize> Shared<N>
    for ContainerStore<B, N, S, L, D>
{
    type Factory = Host;
    type InitError = InitError;
    type RecoveryError = GrowthError;
    type Bounds = ManagementBounds;
    type Values = Recovered<N>;
    const INVALID: InitError = InitError::InvalidShape;
    fn build(
        layout: Layout,
        initial: [u32; N],
        published: usize,
        budget: u64,
        symbols: u64,
    ) -> core::result::Result<Self, InitError> {
        if layout.prefix.checked_add(header::WORDS) != Some(N)
            || S.checked_mul(L as usize) != Some(layout.capacity)
            || D != layout.width
        {
            return Err(InitError::InvalidShape);
        }
        let pool = Pool::try_new(initial, published, budget)?;
        Ok(Self {
            pool,
            layout,
            symbols,
        })
    }
    fn budget_for(published: usize) -> Option<u64> {
        Pool::<B, N, S, L, D>::budget_for(published)
    }
    fn growth_bounds() -> Option<ManagementBounds> {
        Pool::<B, N, S, L, D>::growth_bounds()
    }
    fn trim_bounds(published: usize) -> Option<ManagementBounds> {
        Pool::<B, N, S, L, D>::trim_bounds(published)
    }
    fn recover(self) -> core::result::Result<Self::Values, GrowthError> {
        let (prefix, pages) = self.pool.into_pages()?;
        Ok(Recovered {
            prefix,
            pages,
            width: L as usize * (D + 3),
        })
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

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: usize, H: Notify>
    WaitManage<H> for ContainerStore<B, N, S, L, D>
{
    type Management<'a>
        = Management<'a, Pool<B, N, S, L, D>, &'a H>
    where
        H: 'a;
    fn wait_management<'a>(&'a self, notify: &'a H) -> Self::Management<'a> {
        self.pool.wait_management(notify)
    }
}

impl<
    B: stm_spi::SegmentedRebase,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: usize,
    H: Notify,
> WaitResume<H> for ContainerStore<B, N, S, L, D>
{
    type Right<'a>
        = crate::Resumed<'a, Pool<B, N, S, L, D>, &'a H>
    where
        H: 'a;
    fn wait_resume<'a>(
        &'a mut self,
        notify: &'a H,
    ) -> core::result::Result<Option<Self::Right<'a>>, stm::RebaseError> {
        self.pool.wait_resume(notify)
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: usize, H: Notify>
    WaitGrow<H> for ContainerStore<B, N, S, L, D>
{
    type Manager<const R: usize, const W: usize> = SizedManager<B, R, W>;
    type Output<'a, U>
        = GrowthRun<'a, Pool<B, N, S, L, D>, U, &'a H>
    where
        H: 'a;
    fn wait_grow<'a, U: UserReport, const R: usize, const W: usize>(
        &'a self,
        notify: &'a H,
        request: impl FnMut() -> U,
        manager: &mut Self::Manager<R, W>,
        growth: GrowthPolicy,
    ) -> Self::Output<'a, U> {
        self.pool.wait_grow(notify, request, manager, growth)
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: usize, H: Notify>
    WaitGrowStep<H> for ContainerStore<B, N, S, L, D>
{
    type Failure<'a>
        = GrowthStatus<'a, Pool<B, N, S, L, D>, &'a H>
    where
        H: 'a;
    fn wait_grow_once<'a, const R: usize, const W: usize>(
        &'a self,
        notify: &'a H,
        shortage: stm::SegmentedError,
        manager: &mut Self::Manager<R, W>,
        allow_addition: bool,
    ) -> GrowthStep<Self::Failure<'a>> {
        self.pool
            .grow_once(notify, shortage, manager, allow_addition)
    }
}
