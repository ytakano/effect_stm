//! Typed bindings and outcomes for a store's single segmented pool.
//! The host owner explicitly adds and trims segments outside DSL transactions.

use crate::{AttemptState, Error, Fault, Report};
use core::{marker::PhantomData, ops::ControlFlow, ptr};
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
pub struct SegmentedPool<const S: usize, const L: u32, const D: u32, M, T = u32>(
    PhantomData<(M, T)>,
);

/// Implemented by generated record types and the scalar default.
pub trait NodeCells {
    const CELLS: usize;
}
impl NodeCells for u32 {
    const CELLS: usize = 1;
}

pub struct Cell;
pub struct Array<const L: u32>;
pub struct Arena<const L: u32, const D: u32>;

pub struct Handle<'a, O, Kind> {
    owner: &'a O,
    slot: usize,
    marker: PhantomData<Kind>,
}

impl<O, K> Handle<'_, O, K> {
    #[doc(hidden)]
    pub fn bind(self, owner: &O) -> Result<usize, Error> {
        if !ptr::eq(self.owner, owner) {
            return Err(Error::ForeignStore);
        }
        Ok(self.slot)
    }
}

impl<O: PoolOwner<Pool = K>, K: PoolShape> Handle<'_, O, K> {
    #[doc(hidden)]
    pub fn bind_worker(self, owner: &O) -> Result<(usize, usize), Error> {
        // Reject another owner before consulting its layout.
        let slot = self.bind(owner)?;
        let base = owner.header_base();
        let lists = usize::try_from(K::LISTS).map_err(|_| Error::OutOfBounds)?;
        let worker = slot
            .checked_sub(base)
            .filter(|&i| i < lists)
            .ok_or(Error::OutOfBounds)?;
        base.checked_add(header::WORDS - 1)
            .and_then(|n| n.checked_add(lists))
            .ok_or(Error::OutOfBounds)?;
        Ok((base, worker))
    }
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

    fn pool(&self) -> Handle<'_, Self, Self::Pool> {
        Handle {
            owner: self,
            slot: self.header_base(),
            marker: PhantomData,
        }
    }

    /// Encode the preferred list in the existing slot word. The full
    /// header has at least as many slots as lists, even for J = 1.
    fn pool_for_worker(&self, worker: usize) -> Handle<'_, Self, Self::Pool>
    where
        Self::Pool: PoolShape,
    {
        let base = self.header_base();
        // usize::MAX is outside any valid header. Invalid shapes and
        // overflowing external bases are rejected when binding the handle.
        let slot = usize::try_from(Self::Pool::LISTS)
            .ok()
            .and_then(|j| worker.checked_rem(j))
            .and_then(|r| base.checked_add(r))
            .unwrap_or(usize::MAX);
        Handle {
            owner: self,
            slot,
            marker: PhantomData,
        }
    }
    fn tvar(&self, slot: usize) -> Result<Handle<'_, Self, Cell>, Error> {
        region(self, slot, 1)
    }
    fn array<const L: u32>(&self, slot: usize) -> Result<Handle<'_, Self, Array<L>>, Error> {
        region(
            self,
            slot,
            usize::try_from(L).map_err(|_| Error::OutOfBounds)?,
        )
    }
    fn arena<const L: u32, const D: u32>(
        &self,
        slot: usize,
    ) -> Result<Handle<'_, Self, Arena<L, D>>, Error> {
        if L == 0 || !matches!(D, 1 | 2) {
            return Err(Error::OutOfBounds);
        }
        let len = usize::try_from(L)
            .ok()
            .and_then(|n| n.checked_mul(1 + D as usize))
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::OutOfBounds)?;
        region(self, slot, len)
    }
}

fn region<O: PoolOwner, K>(owner: &O, slot: usize, len: usize) -> Result<Handle<'_, O, K>, Error> {
    if len == 0
        || slot
            .checked_add(len)
            .is_none_or(|end| end > owner.header_base())
    {
        return Err(Error::OutOfBounds);
    }
    Ok(Handle {
        owner,
        slot,
        marker: PhantomData,
    })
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
