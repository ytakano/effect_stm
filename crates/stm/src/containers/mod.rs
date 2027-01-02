//! Checked storage primitives for the container dialect of `stm_module!`.
//! Only the generated module owns the store. No public application handle
//! gives access to its underlying attempt or to allocation metadata.
use crate::{Attempt, Backend, Fault, Policy, segmented::header};
mod branch;
#[doc(hidden)]
pub use branch::Branch;
mod codec;
pub use codec::{Codec, FixedStr, SymbolId, Symbols};
mod linear;
mod local;
mod node_pool;
mod recovery;
mod tree;
pub use linear::{Deque, List, Ring};
#[doc(hidden)]
pub use local::{
    LocalArray, LocalBitSet, LocalQueue, LocalVec, TypedLocalArray, TypedLocalQueue, TypedLocalVec,
};
#[doc(hidden)]
pub use node_pool::NodePool;
pub use recovery::{Image, Sequence, entries, sequence};
pub use tree::Tree;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Empty,
    Full,
    Limit,
    Missing,
    PoolExhausted,
    /// A shared root or a live node still points to the node being freed.
    StillReferenced,
    Invalid,
    Poisoned,
    Stm(Fault),
    RetryLimit {
        last: crate::ConflictReason,
    },
}
impl core::fmt::Display for Failure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Stm(fault) => write!(f, "transaction fault: {fault:?}"),
            Self::RetryLimit { last } => write!(f, "retry limit reached at {last:?}"),
            other => write!(f, "container operation failed: {other:?}"),
        }
    }
}

impl core::error::Error for Failure {}

impl From<Fault> for Failure {
    fn from(value: Fault) -> Self {
        Self::Stm(value)
    }
}
pub type Result<T> = core::result::Result<T, Failure>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Layout {
    pub prefix: usize,
    pub capacity: usize,
    pub width: usize,
}
impl Layout {
    pub const fn new(prefix: usize, capacity: usize, width: usize) -> Self {
        assert!(capacity < 1 << 31 && width > 0 && prefix <= u32::MAX as usize);
        Self {
            prefix,
            capacity,
            width,
        }
    }
    pub const fn words(self) -> usize {
        self.prefix + header::WORDS + self.capacity * (self.width + 3)
    }
    /// A shared store with no fixed nodes needs no fixed pool header.
    pub const fn fixed_words(self) -> usize {
        if self.capacity == 0 {
            self.prefix
        } else {
            self.words()
        }
    }
    pub fn initialize(self, values: &mut [u32]) {
        assert_eq!(values.len(), self.words());
        values.fill(0);
        let p = self.prefix;
        values[p + header::FREE] = self.capacity as u32;
        values[p + header::PUBLISHED] = u32::from(self.capacity > 0);
        values[p + header::HEAD] = u32::from(self.capacity > 0);
        for i in 1..self.capacity {
            values[p + header::WORDS + i * (self.width + 3) - 1] = (i + 1) as u32;
        }
    }
}

/// Private state of one generated body. Static-budget paths specialize M to false.
#[doc(hidden)]
pub struct Tx<'a, A: Attempt, const M: bool> {
    raw: &'a mut A,
    layout: Layout,
    remaining: u32,
    per_segment: u32,
    primary_prefix: usize,
    initial_free: Option<u32>,
}
impl<'a, A: Attempt, const M: bool> Tx<'a, A, M> {
    pub fn new(raw: &'a mut A, layout: Layout, budget: u32) -> Self {
        Self {
            raw,
            layout,
            remaining: budget,
            per_segment: layout.capacity as u32,
            primary_prefix: layout.prefix,
            initial_free: None,
        }
    }
    /// Only the primary pool can trigger growth. A nested fixed pool sits
    /// strictly before that pool and has an independent free list.
    #[inline]
    pub fn select(&mut self, layout: Layout, per_segment: u32) {
        self.layout = layout;
        self.per_segment = per_segment;
    }
    fn observe_free(&mut self, free: u32) {
        if self.layout.prefix == self.primary_prefix {
            self.initial_free.get_or_insert(free);
        }
    }
    #[inline]
    pub fn tick(&mut self) -> Result<()> {
        self.ticks(1)
    }
    /// Charge a block of work before performing any of it.
    #[doc(hidden)]
    #[inline]
    pub fn ticks(&mut self, n: u32) -> Result<()> {
        if M {
            self.remaining = self.remaining.checked_sub(n).ok_or(Fault::Budget)?;
        }
        Ok(())
    }
    #[inline]
    pub fn read(&mut self, slot: usize) -> Result<u32> {
        self.tick()?;
        Ok(self.raw.read(slot)?)
    }
    #[inline]
    pub fn read_single(&mut self, slot: usize) -> Result<u32> {
        self.tick()?;
        Ok(self.raw.read_single(slot)?)
    }
    #[inline]
    pub fn write(&mut self, slot: usize, v: u32) -> Result<()> {
        self.tick()?;
        Ok(self.raw.write(slot, v)?)
    }
    #[inline]
    pub fn write_after_single(&mut self, slot: usize, v: u32) -> Result<()> {
        self.tick()?;
        Ok(self.raw.write_after_single(slot, v)?)
    }
    pub fn load<T: Codec>(&mut self, slot: usize) -> Result<T> {
        self.load_with_width::<T, 64>(slot)
    }
    fn load_with_width<T: Codec, const BUF: usize>(&mut self, slot: usize) -> Result<T> {
        let mut data = [0; BUF];
        let words = data.get_mut(..T::WORDS).ok_or(Failure::Invalid)?;
        for (i, v) in words.iter_mut().enumerate() {
            *v = self.read(slot.checked_add(i).ok_or(Failure::Invalid)?)?;
        }
        T::decode(words)
    }
    pub fn store<T: Codec>(&mut self, slot: usize, value: T) -> Result<()> {
        self.store_with_width::<T, 64>(slot, value)
    }
    fn store_with_width<T: Codec, const BUF: usize>(
        &mut self,
        slot: usize,
        value: T,
    ) -> Result<()> {
        let mut data = [0; BUF];
        let words = data.get_mut(..T::WORDS).ok_or(Failure::Invalid)?;
        // Unit is a valid zero-word payload, malformed arrays are not.
        if T::WORDS == 0 && !value.valid(0) {
            return Err(Failure::Invalid);
        }
        value.encode(words);
        for (i, &v) in words.iter().enumerate() {
            self.write(slot.checked_add(i).ok_or(Failure::Invalid)?, v)?;
        }
        Ok(())
    }
    fn bits(&self) -> u32 {
        usize::BITS - self.layout.capacity.leading_zeros()
    }
    fn published(&mut self) -> Result<u32> {
        self.read(self.layout.prefix + header::PUBLISHED)?
            .checked_mul(self.per_segment)
            .filter(|&n| n <= self.layout.capacity as u32)
            .ok_or(Failure::Invalid)
    }
    fn state(&self, n: u32, limit: u32) -> Result<usize> {
        if n == 0 || n > limit {
            return Err(Fault::InvalidRef.into());
        }
        Ok(self.layout.prefix + header::WORDS + (n as usize - 1) * (self.layout.width + 3))
    }
    pub fn alloc(&mut self, owner: usize) -> Result<u32> {
        let p = self.layout.prefix;
        let published = self.published()?;
        let free = self.read(p + header::FREE)?;
        self.observe_free(free);
        let n = self.read(p + header::HEAD)?;
        if owner >= p || free > published || (n == 0) != (free == 0) {
            return Err(Failure::Invalid);
        }
        if free == 0 {
            return Err(Failure::PoolExhausted);
        }
        let slot = self.state(n, published)?;
        let status = self.read(slot)?;
        let next = self.read(slot + 2 + self.layout.width)?;
        let bits = self.bits();
        if status & 1 != 0 || next > published || next == n || (next == 0) != (free == 1) {
            return Err(Failure::Invalid);
        }
        if status >> 1 >= u32::MAX >> bits {
            return Err(Fault::GenerationExhausted.into());
        }
        self.write(p + header::HEAD, next)?;
        self.write(p + header::FREE, free - 1)?;
        self.write(slot, status + 3)?;
        for i in 0..self.layout.width {
            self.write(slot + 1 + i, 0)?;
        }
        self.write(slot + 1 + self.layout.width, owner as u32)?;
        Ok((((status >> 1) + 1) << bits) | n)
    }
    pub fn resolve(&mut self, owner: usize, id: u32) -> Result<usize> {
        let bits = self.bits();
        let published = self.published()?;
        let slot = self.state(id & ((1 << bits) - 1), published)?;
        let generation = id >> bits;
        if generation == 0
            || self.read(slot)? != (generation << 1 | 1)
            || self.read(slot + 1 + self.layout.width)? as usize != owner
        {
            return Err(Fault::InvalidRef.into());
        }
        Ok(slot + 1)
    }
    pub fn reassign(&mut self, owner: usize, id: u32, new_owner: usize) -> Result<()> {
        if new_owner >= self.layout.prefix {
            return Err(Failure::Invalid);
        }
        let node = self.resolve(owner, id)?;
        self.write(node + self.layout.width, new_owner as u32)
    }
    pub fn free(&mut self, owner: usize, id: u32) -> Result<()> {
        let slot = self.resolve(owner, id)? - 1;
        let bits = self.bits();
        let n = id & ((1 << bits) - 1);
        let p = self.layout.prefix;
        let published = self.published()?;
        let free = self.read(p + header::FREE)?;
        self.observe_free(free);
        let next = self.read(p + header::HEAD)?;
        if next > published || next == n || free >= published || (next == 0) != (free == 0) {
            return Err(Failure::Invalid);
        }
        self.write(slot, (id >> bits) << 1)?;
        self.write(slot + 2 + self.layout.width, next)?;
        self.write(p + header::HEAD, n)?;
        self.write(p + header::FREE, free + 1)
    }
}

#[doc(hidden)]
pub trait Storage: 'static {
    /// Set only for stores whose slots keep their identity across attempts.
    const FIXED_CELLS: Option<usize> = None;
    type Backend: Backend;
    type Tx<'a, const R: usize, const W: usize>: Attempt
    where
        Self: 'a;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        cx: &'a mut Context<Self::Backend, R, W>,
    ) -> Result<Self::Tx<'a, R, W>>;
    fn layout(&self) -> Layout;
    fn symbols(&self) -> u64;
    fn per_segment(&self) -> u32 {
        self.layout().capacity as u32
    }
    fn owner_id(&self) -> Option<usize> {
        None
    }
}

#[doc(hidden)]
pub struct Fixed<B: Backend, const N: usize> {
    store: B::Store<N>,
    layout: Layout,
    symbols: u64,
}
impl<B: Backend, const N: usize> Fixed<B, N> {
    pub fn new(layout: Layout) -> Self {
        let mut values = [0; N];
        layout.initialize(&mut values);
        Self::from_words(layout, values, 0)
    }
    pub fn from_words(layout: Layout, values: [u32; N], symbols: u64) -> Self {
        Self {
            store: B::init(values),
            layout,
            symbols,
        }
    }
    pub fn with_symbols(mut self, symbols: u64) -> Self {
        self.symbols = symbols;
        self
    }
    pub fn into_values(self) -> [u32; N] {
        B::into_values(self.store)
    }
}
impl<B: Backend, const N: usize> Storage for Fixed<B, N> {
    const FIXED_CELLS: Option<usize> = Some(N);
    type Backend = B;
    type Tx<'a, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        cx: &'a mut Context<B, R, W>,
    ) -> Result<Self::Tx<'a, R, W>> {
        Ok(B::begin(&self.store, &mut cx.0)?)
    }
    fn layout(&self) -> Layout {
        self.layout
    }
    fn symbols(&self) -> u64 {
        self.symbols
    }
}

/// Shared stores without a dictionary carry their layout in the type.
#[doc(hidden)]
#[repr(transparent)]
pub struct Static<B: Backend, const N: usize, const P: usize, const C: usize, const D: usize>(
    B::Store<N>,
);
impl<B: Backend, const N: usize, const P: usize, const C: usize, const D: usize>
    Static<B, N, P, C, D>
{
    pub fn from_words(values: [u32; N]) -> Self {
        Self(B::init(values))
    }
    pub fn into_values(self) -> [u32; N] {
        B::into_values(self.0)
    }
}
impl<B: Backend, const N: usize, const P: usize, const C: usize, const D: usize> Storage
    for Static<B, N, P, C, D>
{
    const FIXED_CELLS: Option<usize> = Some(N);
    type Backend = B;
    type Tx<'a, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        cx: &'a mut Context<B, R, W>,
    ) -> Result<Self::Tx<'a, R, W>> {
        Ok(B::begin(&self.0, &mut cx.0)?)
    }
    fn layout(&self) -> Layout {
        Layout::new(P, C, D)
    }
    fn symbols(&self) -> u64 {
        0
    }
}
impl<B: crate::Rebase, const N: usize, const P: usize, const C: usize, const D: usize> Maintain
    for Static<B, N, P, C, D>
{
    fn rebase(&mut self) -> core::result::Result<(), crate::RebaseError> {
        B::rebase(&mut self.0)
    }
}

#[repr(transparent)]
pub struct Context<B: Backend, const R: usize, const W: usize>(B::Scratch<R, W>);
impl<B: Backend, const R: usize, const W: usize> Default for Context<B, R, W> {
    fn default() -> Self {
        Self::new()
    }
}
impl<B: Backend, const R: usize, const W: usize> Context<B, R, W> {
    pub fn new() -> Self {
        Self(B::scratch())
    }
    /// Snapshot all attempts since the last call to `take_counters`.
    pub fn specialization_details(&self) -> Option<stm_spi::SpecializationDetails> {
        B::specialization_details(&self.0)
    }
    pub fn take_counters(&mut self) -> Option<crate::Counters> {
        B::take_counters(&mut self.0)
    }
    /// Scheduling hint after a conflict, invalidated on the next begin.
    pub fn last_conflict_slot(&self) -> Option<usize> {
        B::last_conflict_slot(&self.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct Report<T> {
    pub result: Result<T>,
    pub attempts: u32,
    pub conflicts: u32,
    pub reasons: [u32; 5],
    pub shortage: Option<crate::SegmentedError>,
}
impl<T> Report<T> {
    /// Convert a fixed-store report for a synchronous dispatcher. Growth
    /// details and diagnostic counters stay on the direct API.
    #[doc(hidden)]
    pub fn into_dispatch(self) -> crate::dispatch::Report<T, crate::dispatch::SharedError> {
        use crate::{Error, dispatch::SharedError};
        crate::dispatch::Report {
            result: self.result.map_err(|failure| match failure {
                Failure::Stm(fault) => SharedError::Stm(Error::terminal(fault)),
                Failure::RetryLimit { last } => SharedError::Stm(Error::RetryLimit { last }),
                other => SharedError::Container(other),
            }),
            attempts: self.attempts,
            conflicts: self.conflicts,
        }
    }
}

/// Retry accounting only. The generated module owns the private loop.
///
/// ```compile_fail
/// use stm::containers::execute;
/// ```
#[doc(hidden)]
#[derive(Default)]
pub struct Retries {
    reasons: [u32; 5],
    conflicts: u32,
}
impl Retries {
    #[inline]
    pub fn finish_with_backoff<B: Backend, T, const R: usize, const W: usize>(
        &mut self,
        policy: Policy,
        result: Result<T>,
        shortage: Option<crate::SegmentedError>,
        cx: &mut Context<B, R, W>,
    ) -> Option<Report<T>> {
        use stm_spi::AttemptOutcome::*;
        let event = match result {
            Ok(_) => Committed,
            Err(Failure::Stm(Fault::Conflict(reason))) => Conflict(reason),
            Err(_) => Aborted,
        };
        B::record_attempt(&mut cx.0, event);
        let report = self.finish(policy, result, shortage);
        if let Conflict(reason) = event
            && report.is_none()
        {
            B::retry_backoff(&cx.0, reason, self.conflicts);
        }
        report
    }

    pub fn finish<T>(
        &mut self,
        policy: Policy,
        mut result: Result<T>,
        shortage: Option<crate::SegmentedError>,
    ) -> Option<Report<T>> {
        let attempts = self.conflicts + 1;
        if let Err(Failure::Stm(Fault::Conflict(last))) = result {
            self.conflicts += 1;
            self.reasons[last as usize] += 1;
            if attempts < policy.max_attempts {
                return None;
            }
            result = Err(Failure::RetryLimit { last });
        }
        Some(Report {
            result,
            attempts,
            conflicts: self.conflicts,
            reasons: self.reasons,
            shortage,
        })
    }
}
impl<'a, A: Attempt, const M: bool> Tx<'a, A, M> {
    pub fn begin(raw: &'a mut A, db: &impl Storage, policy: Policy) -> Self {
        let mut tx = Self::new(raw, db.layout(), policy.instruction_budget());
        tx.per_segment = db.per_segment();
        tx
    }
    pub fn shortage(&self, owner: Option<usize>) -> Option<crate::SegmentedError> {
        if self.layout.prefix != self.primary_prefix {
            return None;
        }
        Some(crate::SegmentedError::PoolExhausted {
            owner: owner?,
            required: self.initial_free?.checked_add(1)?,
        })
    }
}

/// Select a host implementation without requiring physical sizes from the user.
#[doc(hidden)]
pub trait Factory<B: Backend, const N: usize, const S: usize, const L: u32, const D: usize> {
    type Store: Managed<Backend = B>;
}

/// Host SPI for shared declarations. The selected factory must preserve the
/// supplied prefix and initialize only the final segmented header.
#[doc(hidden)]
pub trait Shared<const N: usize>: Managed + Sized {
    type Factory;
    type InitError;
    type RecoveryError;
    type Bounds;
    type Values: Image;
    const INVALID: Self::InitError;
    fn build(
        layout: Layout,
        initial: [u32; N],
        published: usize,
        budget: u64,
        symbols: u64,
    ) -> core::result::Result<Self, Self::InitError>;
    fn budget_for(published: usize) -> Option<u64>;
    fn growth_bounds() -> Option<Self::Bounds>;
    fn trim_bounds(published: usize) -> Option<Self::Bounds>;
    fn recover(self) -> core::result::Result<Self::Values, Self::RecoveryError>;
}

/// A host can provision a fresh segmented store without exposing its raw cells.
#[doc(hidden)]
pub trait Managed: Storage {
    type Management<'a>
    where
        Self: 'a;
    fn empty(layout: Layout, published: usize, budget: u64, symbols: u64) -> Result<Self>
    where
        Self: Sized;
    fn management(&self) -> Self::Management<'_>;
}
impl<B: Backend, const R: usize, const W: usize> Context<B, R, W> {
    #[doc(hidden)]
    pub fn scratch_ref(&self) -> &B::Scratch<R, W> {
        &self.0
    }
    #[doc(hidden)]
    pub fn scratch(&mut self) -> &mut B::Scratch<R, W> {
        &mut self.0
    }
}

/// Exclusive maintenance never exposes the raw storage to the caller.
#[doc(hidden)]
pub trait Maintain: Storage {
    fn rebase(&mut self) -> core::result::Result<(), crate::RebaseError>;
}
impl<B: crate::Rebase, const N: usize> Maintain for Fixed<B, N> {
    fn rebase(&mut self) -> core::result::Result<(), crate::RebaseError> {
        B::rebase(&mut self.store)
    }
}
#[doc(hidden)]
pub trait Resume: Managed + Maintain {
    type Right<'a>
    where
        Self: 'a;
    fn resume_growth(
        &mut self,
    ) -> core::result::Result<Option<Self::Right<'_>>, crate::RebaseError>;
}
