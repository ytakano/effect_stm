//! Checked logical slots for the header and the trailing bands in each segment.
use super::{SegmentedPool, header};
use crate::{Bitmap, FreeList, HierarchicalBitmap, WorkerFreeList};

mod sealed {
    pub trait Sealed {}
    pub trait Shape {}
}

/// A segmented-only LIFO stack of free node numbers.
pub struct Indexed;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    FreeList,
    WorkerFreeList(u32),
    Indexed,
    Bitmap,
    HierarchicalBitmap,
}

pub trait SegmentedPolicy: sealed::Sealed {
    const POLICY: Policy;
}

impl sealed::Sealed for FreeList {}
impl SegmentedPolicy for FreeList {
    const POLICY: Policy = Policy::FreeList;
}
impl<const J: u32> sealed::Sealed for WorkerFreeList<J> {}
impl<const J: u32> SegmentedPolicy for WorkerFreeList<J> {
    const POLICY: Policy = Policy::WorkerFreeList(J);
}
impl sealed::Sealed for Indexed {}
impl SegmentedPolicy for Indexed {
    const POLICY: Policy = Policy::Indexed;
}
impl sealed::Sealed for Bitmap {}
impl SegmentedPolicy for Bitmap {
    const POLICY: Policy = Policy::Bitmap;
}
impl sealed::Sealed for HierarchicalBitmap {}
impl SegmentedPolicy for HierarchicalBitmap {
    const POLICY: Policy = Policy::HierarchicalBitmap;
}

/// Describes the list count independently of an external owner's SPI.
/// Only the worker-specific constructor requires this sealed bound.
#[doc(hidden)]
pub trait PoolShape: sealed::Shape {
    const LISTS: u32;
}

impl<const S: usize, const L: u32, M: SegmentedPolicy, T> sealed::Shape
    for SegmentedPool<S, L, M, T>
{
}
impl<const S: usize, const L: u32, M: SegmentedPolicy, T> PoolShape for SegmentedPool<S, L, M, T> {
    const LISTS: u32 = match M::POLICY {
        Policy::WorkerFreeList(j) if j as u128 > S as u128 * L as u128 => 0,
        Policy::WorkerFreeList(j) => j,
        _ => 1,
    };
}

/// Geometry for the maximum logical capacity. The caller checks publication
/// and the actual fixed prefix size before accessing any slot.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    policy: Policy,
    capacity: u32,
    length: u32,
    stride: usize,
    width: usize,
    levels: u32,
}

impl Layout {
    pub const fn new(policy: Policy, s: usize, l: u32, cells: usize) -> Option<Self> {
        let capacity = s as u128 * l as u128;
        if capacity == 0 || capacity >= (1 << 31) || cells == 0 {
            return None;
        }
        let mut levels = 0;
        let mut band = 0;
        match policy {
            Policy::Indexed => band = l as u64,
            Policy::WorkerFreeList(j) if j == 0 || j as u128 > capacity => return None,
            Policy::Bitmap | Policy::HierarchicalBitmap => {
                let mut span = 32;
                loop {
                    levels += 1;
                    band += (l as u64).div_ceil(span);
                    if matches!(policy, Policy::Bitmap) || span >= capacity as u64 {
                        break;
                    }
                    span *= 32;
                }
            }
            _ => {}
        }
        let stride = 1 + cells as u128;
        let width = l as u128 * stride + band as u128;
        if width * s as u128 > usize::MAX as u128 {
            return None;
        }
        let layout = Self {
            policy,
            capacity: capacity as u32,
            length: l,
            stride: stride as usize,
            width: width as usize,
            levels,
        };
        if width * s as u128 + layout.header_words() as u128 > usize::MAX as u128 {
            return None;
        }
        Some(layout)
    }

    pub const fn header_words(self) -> usize {
        match self.policy {
            Policy::WorkerFreeList(j) => header::WORDS + (j as usize - 1),
            _ => header::WORDS,
        }
    }

    /// Header and all logical segments, excluding ordinary prefix cells.
    /// Construction checked the product and sum against usize::MAX.
    pub const fn minimum_words(self) -> usize {
        self.header_words() + self.width * (self.capacity / self.length) as usize
    }

    pub const fn segment_words(self) -> usize {
        self.width
    }

    pub const fn levels(self) -> u32 {
        self.levels
    }

    /// The first list uses the legacy head slot. Extra heads follow the header.
    #[inline]
    pub fn head(self, base: usize, list: u32) -> Option<usize> {
        let lists = match self.policy {
            Policy::WorkerFreeList(j) => j,
            Policy::FreeList => 1,
            _ => return None,
        };
        if list >= lists {
            return None;
        }
        base.checked_add(self.header_words())?;
        base.checked_add(if list == 0 {
            header::HEAD
        } else {
            header::WORDS + (list as usize - 1)
        })
    }

    #[inline]
    fn segment(self, n: usize, i: u32) -> Option<usize> {
        if i >= self.capacity || n < self.header_words() {
            return None;
        }
        let offset = (i / self.length) as usize * self.width;
        // Check through the end, including every payload and band slot.
        n.checked_add(offset + self.width)?;
        Some(n + offset)
    }

    #[inline]
    pub fn state(self, n: usize, number: u32) -> Option<usize> {
        let i = number.checked_sub(1)?;
        Some(self.segment(n, i)? + (i % self.length) as usize * self.stride)
    }

    /// The last payload cell holds a one-based successor only while the node is free.
    /// As with state(), callers are responsible for checking publication and liveness.
    #[inline]
    pub fn free_link(self, n: usize, number: u32) -> Option<usize> {
        match self.policy {
            Policy::FreeList | Policy::WorkerFreeList(_) => {
                Some(self.state(n, number)? + (self.stride - 1))
            }
            _ => None,
        }
    }

    #[inline]
    fn band(self, n: usize, i: u32) -> Option<usize> {
        Some(self.segment(n, i)? + self.length as usize * self.stride)
    }

    #[inline]
    pub fn index(self, n: usize, t: u32) -> Option<usize> {
        if self.policy != Policy::Indexed {
            return None;
        }
        Some(self.band(n, t)? + (t % self.length) as usize)
    }

    /// A word belongs to the segment containing its first covered node.
    /// Each level reserves enough space even at unaligned segment boundaries.
    #[inline]
    pub fn word(self, n: usize, depth: u32, q: u32) -> Option<usize> {
        if depth >= self.levels {
            return None;
        }
        let mut span = 32u64;
        let mut offset = 0;
        for _ in 0..depth {
            offset += u64::from(self.length).div_ceil(span);
            span *= 32;
        }
        let i = u32::try_from(u64::from(q).checked_mul(span)?).ok()?;
        let first = u64::from(i - i % self.length).div_ceil(span);
        Some(self.band(n, i)? + (offset + u64::from(q) - first) as usize)
    }
}
