//! Node layout and initialization. The reservation travels with the store.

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
    WorkerFreeList(u32),
}

/// One shared head. Free nodes store the next one-based number in link zero.
pub struct FreeList;

impl sealed::Sealed for FreeList {}

impl PoolPolicy for FreeList {
    const KIND: PoolKind = PoolKind::FreeList;
}

/// Partition nodes among `S` lists by zero-based index modulo `S`.
/// Search starts at the logical worker's list and wraps around once.
/// Initialization requires `1 <= S <= L`.
pub struct WorkerFreeList<const S: u32>;
impl<const S: u32> sealed::Sealed for WorkerFreeList<S> {}
impl<const S: u32> PoolPolicy for WorkerFreeList<S> {
    const KIND: PoolKind = PoolKind::WorkerFreeList(S);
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
/// The default value type preserves the single-word pool API.
pub struct Pool<const L: u32, const D: u32, M, T = u32> {
    range: Range<usize>,
    marker: PhantomData<(M, T)>,
}

/// A pool reservation in the same parameter order as `with_typed_pool`.
pub type TypedPool<const L: u32, const D: u32, T, M> = Pool<L, D, M, T>;

impl<const L: u32, const D: u32, M: PoolPolicy> Pool<L, D, M> {
    #[doc(hidden)]
    pub fn initialize(values: &mut [u32], base: usize) -> Result<Self, Error> {
        Self::initialize_with_cells(values, base, 1)
    }
}

impl<const L: u32, const D: u32, M: PoolPolicy, T> Pool<L, D, M, T> {
    // Only a generated constructor can install this in its store. The sealed
    // node type supplies the cell count before the backend sees the values.
    #[doc(hidden)]
    pub fn initialize_with_cells(
        values: &mut [u32],
        base: usize,
        width: usize,
    ) -> Result<Self, Error> {
        let invalid = Error::OutOfBounds;
        if L == 0 || L > 0x7fff_ffff || !matches!(D, 1 | 2) || width == 0 {
            return Err(invalid);
        }
        let len = usize::try_from(L).map_err(|_| invalid)?;
        let link = width.checked_add(1).ok_or(invalid)?;
        let stride = link.checked_add(D as usize).ok_or(invalid)?;
        let nodes = len.checked_mul(stride).ok_or(invalid)?;
        let cells = match M::KIND {
            PoolKind::FreeList => 1,
            PoolKind::WorkerFreeList(s) => {
                if s == 0 || s > L {
                    return Err(invalid);
                }
                s as usize // L fits usize.
            }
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
            PoolKind::FreeList | PoolKind::WorkerFreeList(_) => {
                for (index, head) in management.iter_mut().enumerate() {
                    *head = index as u32 + 1;
                }
                // The last S nodes terminate their respective lists. All
                // earlier nodes link to a number no greater than L.
                for (index, node) in data.chunks_exact_mut(stride).take(len - cells).enumerate() {
                    node[link] = (index + cells + 1) as u32;
                }
            }
        }
        Ok(Self {
            range,
            marker: PhantomData,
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

/// A single arena reservation tagged with its generated record type.
pub struct TypedArena<const L: u32, const D: u32, T> {
    range: Range<usize>,
    record: PhantomData<T>,
}

impl<const L: u32, const D: u32, T> TypedArena<L, D, T> {
    // Only the generated store constructor can install a reservation. It
    // supplies the cell count from its module's sealed record definitions.
    #[doc(hidden)]
    pub fn reserve(base: usize, capacity: usize, cells: usize) -> Result<Self, Error> {
        let invalid = Error::OutOfBounds;
        if L == 0 || !matches!(D, 1 | 2) || cells == 0 {
            return Err(invalid);
        }
        let len = usize::try_from(L).map_err(|_| invalid)?;
        let stride = cells.checked_add(D as usize).ok_or(invalid)?;
        let end = len
            .checked_mul(stride)
            .and_then(|size| size.checked_add(1))
            .and_then(|size| base.checked_add(size))
            .filter(|&end| end <= capacity)
            .ok_or(invalid)?;
        Ok(Self {
            range: base..end,
            record: PhantomData,
        })
    }

    #[doc(hidden)]
    pub fn base(&self) -> usize {
        self.range.start
    }
}

impl<const L: u32, const D: u32, T> sealed::Layout for TypedArena<L, D, T> {}

impl<const L: u32, const D: u32, T> Reservation for TypedArena<L, D, T> {
    fn overlaps(&self, start: usize, end: usize) -> bool {
        start < self.range.end && self.range.start < end
    }
}

impl sealed::Layout for () {}
impl<const L: u32, const D: u32, M, T> sealed::Layout for Pool<L, D, M, T> {}

impl Reservation for () {
    fn overlaps(&self, _: usize, _: usize) -> bool {
        false
    }
}

impl<const L: u32, const D: u32, M, T> Reservation for Pool<L, D, M, T> {
    fn overlaps(&self, start: usize, end: usize) -> bool {
        start < self.range.end && self.range.start < end
    }
}
