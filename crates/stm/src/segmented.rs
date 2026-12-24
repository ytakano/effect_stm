//! Typed bindings and outcomes for a store's single segmented pool.
//! The host owner explicitly adds and trims segments outside DSL transactions.

use crate::{AttemptState, Error, Fault, Report};
use core::{marker::PhantomData, ops::ControlFlow};
use stm_spi::SegmentedStore;

mod layout;
pub use layout::{Indexed, Layout, Policy, PoolShape, SegmentedPolicy};

/// The common header at the end of the fixed prefix, before extra heads.
/// All byte quantities use the low word first.
pub mod header {
    pub const ROOT: usize = 0;
    pub const TAIL: usize = 1;
    pub const HEAD: usize = 2;
    pub const FREE: usize = 3;
    pub const PUBLISHED: usize = 4;
    /// Zero when idle, otherwise one plus the next segment ID.
    pub const RESERVED: usize = 5;
    pub const EPOCH: usize = 6;
    pub const USED_BYTES: usize = 7;
    pub const RESERVED_BYTES: usize = 9;
    pub const BUDGET: usize = 11;
    /// Published mapping, independent of the reservation epoch and node generations.
    pub const TABLE_GENERATION: usize = 13;
    pub const WORDS: usize = TABLE_GENERATION + 1;
}

/// A shape tag carried by the store and the generated binding.
pub struct SegmentedPool<const S: usize, const L: u32, M, T = u32>(PhantomData<(M, T)>);

/// Implemented by generated node types and supported scalar nodes.
pub trait NodeCells {
    const CELLS: usize;
}
impl NodeCells for u32 {
    const CELLS: usize = 1;
}
impl NodeCells for f32 {
    const CELLS: usize = 1;
}
impl NodeCells for f64 {
    const CELLS: usize = 2;
}

/// Trusted owner SPI. The fixed prefix ends with exactly one header,
/// followed by the nodes of its pool. The full capacity must fit usize.
/// The owner must have a unique, stable address during each borrow and
/// issue a distinct ID at construction. The ID and shape are immutable.
/// Never reuse an ID, even after moving or dropping a store. Only verified
/// transactions may access managed words via the low-level attempt SPI.
/// A dynamic owner must read and validate TABLE_GENERATION against the
/// pinned table in begin, before returning the attempt. READ_BOUND includes
/// this one owner read. Immutable owners may omit the check.
/// Direct application writes to the header or node storage are forbidden.
pub trait PoolOwner: SegmentedStore + Sized {
    type Pool;
    fn owner_id(&self) -> usize;
    fn header_base(&self) -> usize;
}

/// Pair a layout with a host-side allocator without linking it into target code.
pub struct Hosted<D, F>(pub D, pub F);

/// The owner authorizes exactly one constructor for a particular prefix length.
/// A downstream factory cannot substitute a different prefix for a host owner
/// or modify its initial values while retaining the host owner's identity.
pub trait LayoutOwner<const N: usize>: PoolOwner {
    type Factory;
}

/// Trusted allocator SPI for generated layouts. Keep the fixed values intact,
/// initialize exactly the trailing header and return a fresh owner. Its header
/// base must remain constant. Applications select a factory via `Hosted`.
pub trait Factory<B, const N: usize, const S: usize, const L: u32, T, M> {
    type Error;
    const INVALID_SHAPE: Self::Error;
    type Owner: PoolOwner<Backend = B, Pool = SegmentedPool<S, L, M, T>>
        + LayoutOwner<N, Factory = Self>;
    fn build(
        self,
        initial: [u32; N],
        published: usize,
        budget: u64,
    ) -> Result<Self::Owner, Self::Error>;
}

/// Associate a generated layout with the same owner used by its constructor.
/// This also permits estimating shared memory before any allocation.
pub trait Plan<B, F> {
    type Owner: PoolOwner<Backend = B>;
}

/// Owner SPI for typed recovery after all users have stopped.
pub trait Recover<const N: usize> {
    type Error;
    fn into_prefix(self) -> Result<[u32; N], Self::Error>;
}

pub trait Managed {
    type Management<'a>
    where
        Self: 'a;
    fn management(&self) -> Self::Management<'_>;
}

/// Borrow the owner and the store's notification policy together. Growth
/// rights obtained from this view must retain the same policy until retired
/// or parked for exclusive maintenance.
pub trait WaitManage<H: crate::Notify> {
    type Management<'a>
    where
        Self: 'a,
        H: 'a;
    fn wait_management<'a>(&'a self, notify: &'a H) -> Self::Management<'a>;
}

pub trait Maintain {
    type Right<'a>
    where
        Self: 'a;
    fn rebase(&mut self) -> Result<(), crate::RebaseError>;
    fn resume_growth(&mut self) -> Result<Option<Self::Right<'_>>, crate::RebaseError>;
}

/// Reattach a parked right to the original notification policy after rebase.
pub trait WaitResume<H: crate::Notify> {
    type Right<'a>
    where
        Self: 'a,
        H: 'a;
    fn wait_resume<'a>(
        &'a mut self,
        notify: &'a H,
    ) -> Result<Option<Self::Right<'a>>, crate::RebaseError>;
}

/// Independent limits on physical additions and fresh user requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GrowthPolicy {
    pub max_additions: u32,
    pub max_resubmissions: u32,
}

/// Implemented only on the low-level owner. Generated stores never forward
/// this method, so an application cannot substitute a synthetic user report.
#[doc(hidden)]
pub trait Grow {
    type Manager<const R: usize, const W: usize>;
    type Output<'a, U>
    where
        Self: 'a;
    fn grow<'a, U: UserReport, const R: usize, const W: usize>(
        &'a self,
        request: impl FnMut() -> U,
        manager: &mut Self::Manager<R, W>,
        growth: GrowthPolicy,
    ) -> Self::Output<'a, U>;
}

/// As for Grow, with the same notifications as manual management operations.
#[doc(hidden)]
pub trait WaitGrow<H: crate::Notify> {
    type Manager<const R: usize, const W: usize>;
    type Output<'a, U>
    where
        Self: 'a,
        H: 'a;
    fn wait_grow<'a, U: UserReport, const R: usize, const W: usize>(
        &'a self,
        notify: &'a H,
        request: impl FnMut() -> U,
        manager: &mut Self::Manager<R, W>,
        growth: GrowthPolicy,
    ) -> Self::Output<'a, U>;
}

/// A single synchronous management pass. Success reports whether a segment
/// was published. A concurrent free can satisfy the shortage without one.
#[doc(hidden)]
#[must_use]
pub struct GrowthStep<F> {
    pub result: Result<bool, F>,
    pub attempts: u128,
    pub conflicts: u128,
}

/// Owner side of the async growth bridge. Finish publication or return the
/// recovery right to the issuer before it can suspend again.
#[doc(hidden)]
pub trait WaitGrowStep<H: crate::Notify>: WaitGrow<H> {
    type Failure<'a>
    where
        Self: 'a,
        H: 'a;
    fn wait_grow_once<'a, const R: usize, const W: usize>(
        &'a self,
        notify: &'a H,
        shortage: SegmentedError,
        manager: &mut Self::Manager<R, W>,
        allow_addition: bool,
    ) -> GrowthStep<Self::Failure<'a>>;
}

/// Generated bridge for issuer-side management. Only the module's opaque
/// shortage can authorize a pass, and the owner checks its store identity.
#[doc(hidden)]
pub trait AsyncGrowthStore: crate::dispatch::AsyncStore {
    type Shortage: Copy + Send + Into<SegmentedError>;
    type Manager<const R: usize, const W: usize>;
    type GrowthFailure<'a>
    where
        Self: 'a;
    fn grow_once<'a, const R: usize, const W: usize>(
        &'a self,
        shortage: Self::Shortage,
        manager: &mut Self::Manager<R, W>,
        allow_addition: bool,
    ) -> GrowthStep<Self::GrowthFailure<'a>>;
}

/// The generated call supplies both the bound request and its private owner.
#[doc(hidden)]
pub trait GrowthCall<C, const R: usize, const W: usize> {
    type Manager;
    type Output;
    fn submit(
        self,
        cx: &mut C,
        policy: crate::Policy,
        manager: &mut Self::Manager,
        growth: GrowthPolicy,
    ) -> Self::Output;
}

#[doc(hidden)]
pub trait UserReport {
    fn counts(&self) -> (u32, u32);
    fn shortage(&self) -> Option<SegmentedError>;
}

impl<T> UserReport for SegmentedReport<T> {
    fn counts(&self) -> (u32, u32) {
        (self.attempts, self.conflicts)
    }
    fn shortage(&self) -> Option<SegmentedError> {
        match self.result {
            Err(shortage @ SegmentedError::PoolExhausted { .. }) => Some(shortage),
            _ => None,
        }
    }
}

impl<T> UserReport for crate::containers::Report<T> {
    fn counts(&self) -> (u32, u32) {
        (self.attempts, self.conflicts)
    }
    fn shortage(&self) -> Option<SegmentedError> {
        if self.result.as_ref().err() == Some(&crate::containers::Failure::PoolExhausted) {
            self.shortage
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentedError {
    Stm(Error),
    Poisoned,
    /// Only the verified empty pool path produces this outcome.
    PoolExhausted {
        owner: usize,
        required: u32,
    },
}

#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub struct SegmentedReport<T> {
    pub result: Result<T, SegmentedError>,
    pub attempts: u32,
    pub conflicts: u32,
}

impl AttemptState {
    /// Only the generated body sets a shortage, immediately before abort.
    /// The underlying SPI retains its fixed fault vocabulary.
    #[doc(hidden)]
    pub fn finish_segmented<T>(
        self,
        result: Result<T, Fault>,
        terminal: Option<SegmentedError>,
    ) -> ControlFlow<SegmentedReport<T>, Self> {
        self.finish(result).map_break(
            |Report {
                 result,
                 attempts,
                 conflicts,
             }| SegmentedReport {
                result: result.map_err(|err| terminal.unwrap_or(SegmentedError::Stm(err))),
                attempts,
                conflicts,
            },
        )
    }
}
