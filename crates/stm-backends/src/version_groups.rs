//! Immutable physical version assignments shared by the 64-bit backends.
use super::version::AtomicVersion;
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::VersionGroups;

const UNASSIGNED: u32 = u32::MAX;

#[repr(C)]
pub struct Cell {
    pub(super) version: AtomicVersion,
    pub(super) value: AtomicU32,
    // Initialized before sharing. Uses the padding after the 32-bit value.
    head: u32,
}

pub struct Store<const N: usize, M> {
    pub(super) cells: [Cell; N],
    // Distinguish simultaneously live zero-cell stores.
    _identity: u8,
    // Keep the map invariant even for marker types with subtyping.
    map: PhantomData<fn(M) -> M>,
}

impl<const N: usize, M: VersionGroups> Store<N, M> {
    pub(super) fn new(initial: [u32; N]) -> Self {
        let mut store = Self {
            cells: initial.map(Cell::new),
            _identity: 0,
            map: PhantomData,
        };
        stm_spi::assign_version_heads::<M, _>(&mut store.cells, |cell| &mut cell.head);
        store
    }

    // The caller has checked the logical slot. Read exactly one physical
    // head, even for cyclic or overlapping descriptions.
    #[inline]
    pub(super) fn head(&self, slot: usize) -> usize {
        if slot >= N {
            // Subtract only within this node. Even a malformed descriptor
            // cannot move a head past the slot or into the fixed prefix.
            if M::NODE_HEADS.is_empty() {
                return slot;
            }
            let offset = (slot - N) % M::NODE_HEADS.len();
            return slot - offset.saturating_sub(M::NODE_HEADS[offset]);
        }
        match self.cells[slot].head {
            UNASSIGNED => slot,
            index => index as usize,
        }
    }

    /// Inspect the effective physical version slot for a logical value.
    #[cfg(feature = "test-hooks")]
    pub fn version_head(&self, slot: usize) -> Option<usize> {
        (slot < N).then(|| self.head(slot))
    }
}

impl Cell {
    pub(super) fn new(value: u32) -> Self {
        Self {
            value: AtomicU32::new(value),
            version: AtomicVersion::new(0),
            head: UNASSIGNED,
        }
    }
}
