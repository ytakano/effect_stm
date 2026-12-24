//! Host-side allocation, restricted management access, and bounded resubmission.
use crate::{
    CancelReport, Change, GrowthError, GrowthReport, InitError, ManagementBounds, PoolStorage,
    PoolStore, PublishFailure, Reservation, Resumed, SizedManager, Spare, TrimManager, TrimOutcome,
};
pub use stm::segmented::GrowthPolicy;
use stm::{
    NoWait, Notify, Policy, PoolOwner, RebaseError, SegmentedError, SegmentedPolicy,
    segmented::{
        Factory, Grow, GrowthCall, GrowthStep, Hosted, LayoutOwner, Maintain, Managed, NodeCells,
        Plan, Recover, UserReport, WaitGrow, WaitManage, WaitResume,
    },
};
use stm_spi::{SegmentedBackend, SegmentedRebase};

pub struct Host;

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy>
    LayoutOwner<N> for PoolStore<B, N, S, L, T, M>
{
    type Factory = Host;
}

/// Select heap-backed ownership for a generated segmented layout.
pub fn segmented<D>(layout: D) -> Hosted<D, Host> {
    Hosted(layout, Host)
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> Factory<B, N, S, L, T, M> for Host
{
    type Owner = PoolStore<B, N, S, L, T, M>;
    type Error = InitError;
    const INVALID_SHAPE: InitError = InitError::InvalidShape;
    fn build(
        self,
        initial: [u32; N],
        published: usize,
        budget: u64,
    ) -> Result<Self::Owner, InitError> {
        PoolStore::try_new(initial, published, budget)
    }
}

/// Shape-dependent costs for a generated layout. Computing them does not
/// construct a store, issue an owner ID, or allocate an initial segment.
pub struct Requirements<O>(core::marker::PhantomData<fn() -> O>);

pub const fn requirements<B: SegmentedBackend, D: Plan<B, Host>>(
    _layout: &D,
) -> Requirements<D::Owner> {
    Requirements(core::marker::PhantomData)
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> Requirements<PoolStore<B, N, S, L, T, M>>
{
    pub const fn budget_for(&self, published: usize) -> Option<u64> {
        PoolStore::<B, N, S, L, T, M>::budget_for(published)
    }
    pub const fn budget_for_state(
        &self,
        high_water: usize,
        published: usize,
        reserved: bool,
    ) -> Option<u64> {
        PoolStore::<B, N, S, L, T, M>::budget_for_state(high_water, published, reserved)
    }
    pub const fn growth_bounds(&self) -> Option<ManagementBounds> {
        PoolStore::<B, N, S, L, T, M>::growth_bounds()
    }
    pub const fn trim_bounds(&self, max_published: usize) -> Option<ManagementBounds> {
        PoolStore::<B, N, S, L, T, M>::trim_bounds(max_published)
    }
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy>
    Recover<N> for PoolStore<B, N, S, L, T, M>
{
    type Error = GrowthError;
    fn into_prefix(self) -> Result<[u32; N], GrowthError> {
        // Dropping the iterator releases every segment, including its metadata.
        self.into_values().map(|(prefix, _)| prefix)
    }
}

/// A borrow that permits management operations but cannot start a raw attempt.
pub struct Management<'a, O, J = NoWait>(&'a O, J);

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> Managed for PoolStore<B, N, S, L, T, M>
{
    type Management<'a>
        = Management<'a, Self>
    where
        Self: 'a;
    fn management(&self) -> Self::Management<'_> {
        Management(self, NoWait)
    }
}

impl<
    'a,
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
    J: Change,
> Management<'a, PoolStore<B, N, S, L, T, M>, J>
{
    #[allow(clippy::type_complexity)]
    pub fn reserve<const R: usize, const W: usize>(
        &self,
        shortage: SegmentedError,
        manager: &mut SizedManager<B, R, W>,
    ) -> GrowthReport<Option<Reservation<'a, PoolStore<B, N, S, L, T, M>, J>>> {
        self.0.reserve_if(shortage, manager, true, self.1)
    }
    pub fn budget_for(&self, published: usize) -> Option<u64> {
        PoolStore::<B, N, S, L, T, M>::budget_for(published)
    }
    pub fn budget_for_state(
        &self,
        high_water: usize,
        published: usize,
        reserved: bool,
    ) -> Option<u64> {
        PoolStore::<B, N, S, L, T, M>::budget_for_state(high_water, published, reserved)
    }
    pub fn growth_bounds(&self) -> Option<ManagementBounds> {
        PoolStore::<B, N, S, L, T, M>::growth_bounds()
    }
    pub fn trim_bounds(&self, max_published: usize) -> Option<ManagementBounds> {
        PoolStore::<B, N, S, L, T, M>::trim_bounds(max_published)
    }
    pub fn storage_info(&self) -> Result<PoolStorage, GrowthError> {
        self.0.storage_info()
    }
    pub fn trim_manager<const R: usize, const W: usize>(
        &self,
        policy: Policy,
        max_published: usize,
    ) -> Result<TrimManager<B, R, W>, GrowthError> {
        PoolStore::<B, N, S, L, T, M>::trim_manager(policy, max_published)
    }
    pub fn try_trim<const R: usize, const W: usize>(
        &self,
        manager: &mut TrimManager<B, R, W>,
        spare: Spare,
    ) -> GrowthReport<TrimOutcome> {
        if self.1.management_closed() {
            return GrowthReport {
                result: Err(GrowthError::InProgress),
                attempts: 0,
                conflicts: 0,
            };
        }
        let report = self.0.try_trim(manager, spare);
        if matches!(
            report.result,
            Ok(TrimOutcome::Removed { .. } | TrimOutcome::Retired { .. })
        ) {
            self.1.notify_change();
        }
        report
    }
    pub fn try_reclaim(&self) -> Result<Option<TrimOutcome>, GrowthError> {
        if self.1.management_closed() {
            return Err(GrowthError::InProgress);
        }
        self.0.try_reclaim()
    }
}

impl<
    B: SegmentedRebase,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> Maintain for PoolStore<B, N, S, L, T, M>
{
    type Right<'a>
        = Resumed<'a, Self>
    where
        Self: 'a;
    fn rebase(&mut self) -> Result<(), RebaseError> {
        self.rebase()
    }
    fn resume_growth(&mut self) -> Result<Option<Self::Right<'_>>, RebaseError> {
        self.resume_growth()
    }
}

/// Complete means the final user request stopped for a reason other than
/// allocation shortage. Its result is available in GrowthRun::user.
#[must_use]
pub enum GrowthStatus<'a, O: PoolOwner, J = NoWait> {
    Complete,
    ResubmissionLimit,
    AdditionLimit,
    Reserve(GrowthError),
    Prepare(CancelReport<'a, O, J>),
    Publish(PublishFailure<'a, O, J>),
}

// The recovery rights have their own formatters. Neither the store nor
// the notification port needs to implement Debug.
impl<O: PoolOwner, J> core::fmt::Debug for GrowthStatus<'_, O, J> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Complete => f.write_str("Complete"),
            Self::ResubmissionLimit => f.write_str("ResubmissionLimit"),
            Self::AdditionLimit => f.write_str("AdditionLimit"),
            Self::Reserve(error) => f.debug_tuple("Reserve").field(error).finish(),
            Self::Prepare(report) => f.debug_tuple("Prepare").field(report).finish(),
            Self::Publish(failure) => f.debug_tuple("Publish").field(failure).finish(),
        }
    }
}

/// The two management phases per resubmission can exceed u64::MAX attempts
/// with maximum u32 limits. Use the same wider accounting for both domains.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub attempts: u128,
    pub conflicts: u128,
}
impl Counts {
    fn add(&mut self, attempts: u32, conflicts: u32) {
        self.attempts += u128::from(attempts);
        self.conflicts += u128::from(conflicts);
    }
}

#[must_use]
pub struct GrowthRun<'a, O: PoolOwner, U, J = NoWait> {
    pub user: U,
    pub status: GrowthStatus<'a, O, J>,
    pub additions: u32,
    pub resubmissions: u32,
    pub user_counts: Counts,
    pub management_counts: Counts,
}

/// Submit a bound generated call. Each resubmission starts a fresh request
/// with its own attempt budget. No management work is performed on Drop.
pub fn run_with_growth<B: SegmentedBackend, C, A, const R: usize, const W: usize>(
    call: A,
    cx: &mut C,
    policy: Policy,
    manager: &mut SizedManager<B, R, W>,
    growth: GrowthPolicy,
) -> A::Output
where
    A: GrowthCall<C, R, W, Manager = SizedManager<B, R, W>>,
{
    call.submit(cx, policy, manager, growth)
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> Grow for PoolStore<B, N, S, L, T, M>
{
    type Manager<const R: usize, const W: usize> = SizedManager<B, R, W>;
    type Output<'a, U>
        = GrowthRun<'a, Self, U>
    where
        Self: 'a;
    fn grow<'a, U: UserReport, const R: usize, const W: usize>(
        &'a self,
        request: impl FnMut() -> U,
        manager: &mut SizedManager<B, R, W>,
        growth: GrowthPolicy,
    ) -> GrowthRun<'a, Self, U> {
        self.grow_with(NoWait, request, manager, growth)
    }
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
    H: Notify,
> WaitManage<H> for PoolStore<B, N, S, L, T, M>
{
    type Management<'a>
        = Management<'a, Self, &'a H>
    where
        Self: 'a,
        H: 'a;
    fn wait_management<'a>(&'a self, notify: &'a H) -> Self::Management<'a> {
        Management(self, notify)
    }
}

impl<
    B: SegmentedRebase,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
    H: Notify,
> WaitResume<H> for PoolStore<B, N, S, L, T, M>
{
    type Right<'a>
        = Resumed<'a, Self, &'a H>
    where
        Self: 'a,
        H: 'a;
    fn wait_resume<'a>(
        &'a mut self,
        notify: &'a H,
    ) -> Result<Option<Self::Right<'a>>, RebaseError> {
        self.resume_with(notify)
    }
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
    H: Notify,
> WaitGrow<H> for PoolStore<B, N, S, L, T, M>
{
    type Manager<const R: usize, const W: usize> = SizedManager<B, R, W>;
    type Output<'a, U>
        = GrowthRun<'a, Self, U, &'a H>
    where
        Self: 'a,
        H: 'a;
    fn wait_grow<'a, U: UserReport, const R: usize, const W: usize>(
        &'a self,
        notify: &'a H,
        request: impl FnMut() -> U,
        manager: &mut Self::Manager<R, W>,
        growth: GrowthPolicy,
    ) -> Self::Output<'a, U> {
        self.grow_with(notify, request, manager, growth)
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
    pub(crate) fn grow_once<const R: usize, const W: usize, J: Change>(
        &self,
        change: J,
        shortage: SegmentedError,
        manager: &mut SizedManager<B, R, W>,
        allow_addition: bool,
    ) -> GrowthStep<GrowthStatus<'_, Self, J>> {
        let mut counts = Counts::default();
        let result = (|| {
            let reserved = self.reserve_if(shortage, manager, allow_addition, change);
            counts.add(reserved.attempts, reserved.conflicts);
            let right = match reserved.result {
                Err(GrowthError::AdditionLimit) => return Err(GrowthStatus::AdditionLimit),
                Err(error) => return Err(GrowthStatus::Reserve(error)),
                Ok(None) => return Ok(false),
                Ok(Some(right)) => right,
            };
            let prepared = right.prepare(manager).map_err(|cancel| {
                counts.add(cancel.attempts, cancel.conflicts);
                GrowthStatus::Prepare(cancel)
            })?;
            let published = prepared.publish(manager);
            counts.add(published.attempts, published.conflicts);
            published.result.map_err(GrowthStatus::Publish)?;
            Ok(true)
        })();
        GrowthStep {
            result,
            attempts: counts.attempts,
            conflicts: counts.conflicts,
        }
    }

    fn grow_with<U: UserReport, const R: usize, const W: usize, J: Change>(
        &self,
        change: J,
        mut request: impl FnMut() -> U,
        manager: &mut SizedManager<B, R, W>,
        growth: GrowthPolicy,
    ) -> GrowthRun<'_, Self, U, J> {
        use GrowthStatus::*;
        let mut user_counts = Counts::default();
        let mut management_counts = Counts::default();
        let mut additions = 0;
        let mut resubmissions = 0;
        let (user, status) = loop {
            let user = request();
            let (attempts, conflicts) = user.counts();
            user_counts.add(attempts, conflicts);
            let Some(shortage) = user.shortage() else {
                break (user, Complete);
            };
            if resubmissions == growth.max_resubmissions {
                break (user, ResubmissionLimit);
            }
            let step = self.grow_once(change, shortage, manager, additions < growth.max_additions);
            management_counts.attempts += step.attempts;
            management_counts.conflicts += step.conflicts;
            match step.result {
                Err(status) => break (user, status),
                Ok(added) => additions += u32::from(added),
            }
            resubmissions += 1;
        };
        GrowthRun {
            user,
            status,
            additions,
            resubmissions,
            user_counts,
            management_counts,
        }
    }
}
