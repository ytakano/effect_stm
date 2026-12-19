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
    Bitmap,
    HierarchicalBitmap,
}

/// One shared head. Free nodes store the next one-based number in link zero.
pub struct FreeList;

impl sealed::Sealed for FreeList {}

impl PoolPolicy for FreeList {
    const KIND: PoolKind = PoolKind::FreeList;
}

/// Scan up to one word for every 32 nodes, lowest node number first.
pub struct Bitmap;
impl sealed::Sealed for Bitmap {}
impl PoolPolicy for Bitmap {
    const KIND: PoolKind = PoolKind::Bitmap;
}

/// Search a tree of summary bits. Each set bit denotes a nonempty child word.
pub struct HierarchicalBitmap;
impl sealed::Sealed for HierarchicalBitmap {}
impl PoolPolicy for HierarchicalBitmap {
    const KIND: PoolKind = PoolKind::HierarchicalBitmap;
}

// Each pair gives the valid bit count and word count, leaves first.
fn levels(len: usize, hierarchical: bool) -> impl Iterator<Item = (usize, usize)> {
    core::iter::successors(Some((len, len.div_ceil(32))), move |&(_, words)| {
        (hierarchical && words > 1).then(|| (words, words.div_ceil(32)))
    })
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
            PoolKind::Bitmap | PoolKind::HierarchicalBitmap => {
                levels(len, matches!(M::KIND, PoolKind::HierarchicalBitmap))
                    .try_fold(0usize, |sum, (_, words)| sum.checked_add(words))
                    .ok_or(invalid)?
            }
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
            PoolKind::Bitmap | PoolKind::HierarchicalBitmap => {
                let mut remaining = management;
                for (bits, words) in levels(len, matches!(M::KIND, PoolKind::HierarchicalBitmap)) {
                    let (layer, rest) = remaining.split_at_mut(words);
                    layer.fill(u32::MAX);
                    if bits % 32 != 0 {
                        layer[words - 1] = (1u32 << (bits % 32)) - 1;
                    }
                    remaining = rest;
                }
            }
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
