//! Fixed-pool layout and initialization. The reservation travels with the store.

use crate::Error;
use core::{marker::PhantomData, ops::Range};

mod sealed {
    pub trait Sealed {}
    pub trait Layout {}
}

/// A built-in, statically selected free-space policy.
pub trait PoolPolicy: sealed::Sealed {
    #[doc(hidden)]
    const KIND: PoolKind;
}

#[doc(hidden)]
pub enum PoolKind {
    FreeList,
}

/// One shared head. Free nodes store the next one-based number in link zero.
pub struct FreeList;

impl sealed::Sealed for FreeList {}

impl PoolPolicy for FreeList {
    const KIND: PoolKind = PoolKind::FreeList;
}

/// Layout metadata carried by a generated store with a reserved pool.
pub struct Pool<const L: u32, const D: u32, M> {
    range: Range<usize>,
    policy: PhantomData<M>,
}

impl<const L: u32, const D: u32, M: PoolPolicy> Pool<L, D, M> {
    #[doc(hidden)]
    pub fn initialize(values: &mut [u32], base: usize) -> Result<Self, Error> {
        let invalid = Error::OutOfBounds;
        if L == 0 || L > 0x7fff_ffff || !matches!(D, 1 | 2) {
            return Err(invalid);
        }
        let len = usize::try_from(L).map_err(|_| invalid)?;
        let stride = 2 + D as usize;
        let nodes = len.checked_mul(stride).ok_or(invalid)?;
        let cells = match M::KIND {
            PoolKind::FreeList => 1,
        };
        let end = base
            .checked_add(2)
            .and_then(|n| n.checked_add(nodes))
            .and_then(|n| n.checked_add(cells))
            .ok_or(invalid)?;
        let range = base..end;
        let region = values.get_mut(range.clone()).ok_or(invalid)?;
        region.fill(0);
        let (data, management) = region[2..].split_at_mut(nodes);
        match M::KIND {
            PoolKind::FreeList => {
                management[0] = 1;
                for (index, node) in data.chunks_exact_mut(stride).take(len - 1).enumerate() {
                    // The checked node count fits in 31 bits.
                    node[2] = index as u32 + 2;
                }
            }
        }
        Ok(Self {
            range,
            policy: PhantomData,
        })
    }

    #[doc(hidden)]
    pub fn base(&self) -> usize {
        self.range.start
    }
}

#[doc(hidden)]
pub trait Reservation: sealed::Layout {
    fn overlaps(&self, start: usize, end: usize) -> bool;
}

impl sealed::Layout for () {}
impl<const L: u32, const D: u32, M> sealed::Layout for Pool<L, D, M> {}

impl Reservation for () {
    fn overlaps(&self, _: usize, _: usize) -> bool {
        false
    }
}

impl<const L: u32, const D: u32, M> Reservation for Pool<L, D, M> {
    fn overlaps(&self, start: usize, end: usize) -> bool {
        start < self.range.end && self.range.start < end
    }
}
