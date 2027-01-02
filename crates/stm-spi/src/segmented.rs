//! Optional support for an externally owned segment table.

use crate::{Attempt, Backend, Fault, Rebase, RebaseError};

/// The table borrow lasts until after the STM resources are released.
///
/// This is part of the trusted storage implementation. Given an offset from
/// the end of the fixed prefix, return the same cell throughout the borrow
/// or None for an inaccessible slot. Distinct offsets must never alias.
/// Multiple borrows of any accessible offset must coexist, including
/// during cleanup. Lookup, dereferencing and release of both kinds of
/// guard must be bounded, nonblocking and infallible. They must never
/// allocate, reclaim memory, invoke application code or panic.
pub trait SegmentGuard<C> {
    /// A shared borrow of a cell in this snapshot. A plain reference
    /// suffices for storage already borrowed for the whole attempt.
    type Cell<'a>: core::ops::Deref<Target = C>
    where
        Self: 'a,
        C: 'a;

    fn cell(&self, offset: usize) -> Option<Self::Cell<'_>>;

    /// Supply a dense table of pinned segments and their common width.
    /// Growing logs use this optional operation to avoid a stack array per
    /// write. Every slice must agree with `cell` for the whole callback.
    /// Either return None without invoking it, or call it exactly once and
    /// return its result, with infallible cleanup even after publication.
    fn with_segments<T>(&self, _publish: impl FnOnce(&[&[C]], usize) -> T) -> Option<T> {
        None
    }
}

/// Extends a fixed store with cells governed by its *same* concurrency
/// protocol. Ordinary backends need not implement this trait.
pub trait SegmentedBackend: Backend {
    /// Require the owner to support pinning every published segment at once.
    /// Owners must reject unsupported shapes before the first attempt.
    const NEEDS_PINNED_SEGMENTS: bool = false;

    /// Includes all per-cell metadata. Initialization and destruction are
    /// local and infallible. No backend may retain pointers to retired cells
    /// or require another attempt to finish releasing them. A panic during
    /// destruction is fatal to further management of the affected store.
    type Cell: Send + Sync + 'static;

    fn init_cell(value: u32) -> Self::Cell;
    fn into_value(cell: Self::Cell) -> u32;

    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<Self::Cell>>:
        Attempt;

    /// The STM part of one start. The trusted owner must already hold the
    /// table borrow and supply only cells belonging to this fixed store.
    /// Snapshots of the same store may share unchanged cells at the same
    /// offsets. Never share cells across stores, alias offsets, change the
    /// fixed prefix of a segment or allow direct access to a live cell.
    /// The same offset may name a replacement only after every guard that
    /// could access the old cell and its STM cleanup have ended, the original
    /// mapping has been withdrawn and released, and the replacement has
    /// been fully initialized with the saved generation for each node.
    /// Only the trusted publication attempt can address provisional cells.
    /// Do not carry raw slots or cell references across attempts. Recheck
    /// publication, liveness and generation before following a pool reference.
    /// Slots 0..N address the prefix, slot N+i addresses guard offset i.
    /// Use one log and commit for both. On every exit release STM resources
    /// before dropping the guard. Retain the fixed backend's counter rules.
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Self::Cell>,
    >(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault>;
}

/// Trusted owner SPI for whole-store maintenance. Keep the store and all
/// segments private. Under exclusive ownership, rule out outstanding
/// borrows of every snapshot and account for retired cells first. Then
/// match the header and pending right, check all published segments and
/// any prepared segment, then rebase the prefix and reset each published
/// segment before releasing the table. Never rebase the prefix alone.
///
/// The split lets an owner walk its own descriptors directly without
/// allocating a list of borrows or calling external lookup code after
/// changing metadata. Only the owner exposes a maintenance operation.
pub trait SegmentedRebase: SegmentedBackend + Rebase {
    /// Read a committed header word without starting an observed attempt.
    fn fixed_word<const N: usize>(store: &mut Self::Store<N>, slot: usize) -> Option<u32>;

    /// Require released metadata, and initial metadata if not yet published.
    fn check_segment(cells: &[Self::Cell], prepared: bool) -> Result<(), RebaseError>;

    /// Infallible, callback-free metadata stores only. The owner must have
    /// checked the entire layout, including this segment, before any reset.
    fn reset_segment(cells: &mut [Self::Cell]);
}

/// Poisoning stops the operation. It is never a retryable conflict.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BeginError {
    Poisoned,
    Fault(Fault),
}

/// Owner-side SPI for ordinary attempts. The owner validates store identity
/// before converting handles to store-local slot numbers. It must hide both
/// physical cells and the fixed backend store from untrusted clients.
pub trait SegmentedStore {
    type Backend: SegmentedBackend;
    type Tx<'a, const R: usize, const W: usize>: Attempt
    where
        Self: 'a;

    /// Includes exactly one nonblocking table acquisition. Busy means a
    /// begin conflict, consuming one attempt. Only published segments in
    /// the snapshot are accessible, and it stays pinned through cleanup.
    /// If publication can race with this start, validate the snapshot
    /// generation in the same STM attempt before exposing the transaction.
    /// Abort on mismatch and report a conflict for a fresh attempt.
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        scratch: &'a mut <Self::Backend as Backend>::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, R, W>, BeginError>;
}
