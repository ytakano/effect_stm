//! Bounded TL2. A stable unlocked version no newer than the begin clock
//! belongs to that snapshot: later reservations have larger versions, and
//! all write locks precede reservation. A failed reservation or validation
//! publishes nothing. Successful updates serialize at reservation, once
//! every original observation is confirmed to hold there.

use super::version::{self, AtomicVersion, Version};
use crate::controlled::{Controllable, Held, Region};
use crate::layout::{Destinations, Layout, Segments};
use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{AccessCounts as Counts, Diagnostics},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Fault, Log, Read, Rebase, RebaseError};
use stm_spi::{SegmentGuard, SegmentedBackend, SegmentedRebase};

const LOCKED: Version = 1;
pub(super) const MAX_VERSION: Version = Version::MAX >> 1;

#[inline]
pub(super) fn sample<H: Observer>(
    slot: usize,
    value: &AtomicU32,
    lock: &AtomicVersion,
    rv: Version,
) -> Result<(u32, Version), Fault> {
    let before = version::load::<H>(lock);
    let value = atomic::candidate::<H>(slot, value);
    let after = version::load::<H>(lock);
    if before != after || before & LOCKED != 0 || (before >> 1) > rv {
        return Err(Fault::Conflict(ConflictReason::Read));
    }
    Ok((value, before))
}

#[inline]
pub(super) fn acquire<H: Observer>(
    lock: &AtomicVersion,
    counts: &mut impl Diagnostics,
) -> Result<Version, Fault> {
    let old = version::load::<H>(lock);
    if old & LOCKED != 0 {
        return Err(Fault::Conflict(ConflictReason::WriteLock));
    }
    counts.cas();
    version::cas::<H>(lock, old, old | LOCKED)
        .map_err(|_| Fault::Conflict(ConflictReason::WriteLock))
}

// The clock is unencoded. Even a later validation failure consumes
// this reservation, preventing reuse of a snapshot timestamp.
#[inline]
pub(super) fn reserve<H: Observer>(
    clock: &AtomicVersion,
    limit: Version,
    counts: &mut impl Diagnostics,
) -> Result<Version, Fault> {
    let current = version::load::<H>(clock);
    if current >= limit {
        return Err(Fault::VersionExhausted);
    }
    let wv = current + 1;
    counts.cas();
    #[cfg(feature = "clock-cas")]
    counts.count(|d| &mut d.clock_cas_attempts);
    version::cas::<H>(clock, current, wv)
        .map_err(|_| Fault::Conflict(ConflictReason::ClockReservation))?;
    Ok(wv)
}

/// Only generated read-only bodies opt into a restricted attempt. Pair is
/// a hint: recheck both active logs after any branch restoration.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum Access {
    #[default]
    Ordinary,
    Pair,
    LoggedReadOnly,
    Snapshot(usize),
}

impl Access {
    #[inline]
    pub(super) fn select<const R: usize, const W: usize, T: Copy + Default>(
        &mut self,
        log: &Log<R, W, Version, T>,
        counts: &mut impl Diagnostics,
        elide: bool,
    ) {
        if *self == Self::Ordinary && log.reads().is_empty() && log.writes().is_empty() {
            *self = if elide && R != 0 {
                Self::Snapshot(R)
            } else {
                Self::LoggedReadOnly
            };
            counts.count(|d| &mut d.read_only);
        }
    }

    #[inline]
    pub(super) fn read<
        const SINGLE: bool,
        const N: usize,
        const R: usize,
        const W: usize,
        T: Copy + Default,
    >(
        &mut self,
        log: &mut Log<R, W, Version, T>,
        counts: &mut impl Diagnostics,
        slot: usize,
        sample: impl FnOnce() -> Result<(u32, Version), Fault>,
    ) -> Result<u32, Fault> {
        if let Self::Snapshot(remaining) = self {
            // The verifier bounds operations before capping at N. Even
            // an invalid SPI request cannot bypass R distinct reads.
            if R < N {
                *remaining = remaining.checked_sub(1).ok_or(Fault::ReadFull)?;
            }
            let (value, _) = sample()?;
            counts.count(|d| &mut d.unlogged_reads);
            return Ok(value);
        }
        let len = log.reads().len();
        if SINGLE && len == 0 && log.writes().is_empty() {
            if R == 0 {
                return Err(Fault::ReadFull);
            }
            let (value, before) = sample()?;
            log.record_first(slot, value, before)?;
            counts.count(|d| &mut d.single_reads);
            counts.count(|d| &mut d.read_registrations);
            return Ok(value);
        }
        let observation = if *self == Self::LoggedReadOnly {
            log.shared_with_scan(slot, || counts.scan())?
        } else {
            match log.read_with_scan(slot, || counts.scan())? {
                Read::Pending(value) => return Ok(value),
                Read::Shared(obs) => obs,
            }
        };
        let (value, before) = sample()?;
        observation.record(value, before)?;
        if log.reads().len() != len {
            counts.count(|d| &mut d.read_registrations);
        }
        Ok(value)
    }

    #[inline]
    pub(super) fn write<const SINGLE: bool, const R: usize, const W: usize, T: Copy + Default>(
        &mut self,
        log: &mut Log<R, W, Version, T>,
        counts: &mut impl Diagnostics,
        slot: usize,
        value: u32,
    ) -> Result<(), Fault> {
        if matches!(self, Self::Snapshot(_) | Self::LoggedReadOnly) {
            return Err(Fault::WriteFull);
        }
        if SINGLE && log.write_pair_with_scan(slot, value, T::default(), || counts.scan()) {
            *self = Self::Pair;
            counts.count(|d| &mut d.single_writes);
            return Ok(());
        }
        *self = Self::Ordinary;
        log.write_with_scan(slot, value, T::default(), || counts.scan())
    }

    #[inline]
    pub(super) fn validate_pair<
        const R: usize,
        const W: usize,
        T: Copy + Default,
        D: Diagnostics,
    >(
        self,
        log: &Log<R, W, Version, T>,
        counts: &mut D,
        saved: impl FnOnce(T, &mut D) -> Version,
    ) -> Result<bool, Fault> {
        if self == Self::Pair
            && let ([read], [write]) = (log.reads(), log.writes())
        {
            // The direct comparison inspects one entry in each log.
            counts.scan();
            counts.scan();
            if read.slot != write.slot {
                return Ok(false);
            }
            counts.count(|d| &mut d.self_validations);
            counts.count(|d| &mut d.rechecked_versions);
            if saved(write.metadata, counts) != read.metadata {
                return Err(Fault::Conflict(ConflictReason::Validation));
            }
            return Ok(true);
        }
        Ok(false)
    }
}

/// One strong CAS per available write lock and one per clock reservation.
/// A busy lock, a lost CAS or a failed check ends the attempt immediately.
pub type Tl2 = Bounded<Native, ()>;

/// Diagnostic variant. Counts all CAS attempts, post-reservation validation
/// passes, and entries examined in log lookups and read-set validation
/// (including checked hints and ownership searches). Sorting and fixed
/// store/release passes are excluded. Counts saturate at u64::MAX and
/// reset on take_counters.
pub type Tl2WithCounters = Bounded<Native, Counts>;

pub struct Bounded<H, D>(PhantomData<(H, D)>);

pub struct Cell {
    value: AtomicU32,
    // Encoded as (version << 1) | locked.
    lock: AtomicVersion,
}

pub struct Store<const N: usize> {
    clock: AtomicVersion,
    cells: [Cell; N],
}

impl Tl2 {
    /// Byte offsets of the value and its versioned lock from the store base.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            let base = core::mem::offset_of!(Store<N>, cells) + slot * size_of::<Cell>();
            (
                base + core::mem::offset_of!(Cell, value),
                Some(base + core::mem::offset_of!(Cell, lock)),
            )
        })
    }
}

pub struct Scratch<const R: usize, const W: usize, D> {
    // Both sets save the original unlocked word, not the raw clock.
    log: Log<R, W, Version, Version>,
    counts: D,
}

pub struct Tx<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D,
    L: Layout<Cell> = (),
    G: Region = (),
> {
    control: G,
    layout: L,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, D>,
    rv: Version,
    acquired: usize,
    access: Access,
    hook: PhantomData<H>,
}

impl<H: Observer, D: Diagnostics> Backend for Bounded<H, D> {
    const ID: &'static str = backend_id!("tl2-bounded", Version, D::ENABLED);
    const READ_ONLY_HINT: bool = false;
    const SINGLE_WORD_HINT: bool = false;
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            clock: AtomicVersion::new(0),
            cells: initial.map(Self::init_cell),
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(Self::into_value)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W, D> {
        Scratch {
            log: Log::new(),
            counts: D::default(),
        }
    }

    #[cfg(feature = "conflict-diagnostic")]
    fn record_conflicts<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
        reasons: [u32; 5],
    ) {
        scratch.counts.record_conflicts(reasons);
    }

    fn specialization_details<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
    ) -> Option<stm_spi::SpecializationDetails> {
        scratch.counts.specialization()
    }

    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Scratch<R, W, D>,
    ) -> Option<Counters> {
        scratch.counts.take()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        Tx::begin(store, scratch, ())
    }
}

impl<C: stm_spi::LocalControl, H: Observer, D: Diagnostics> Controllable<C> for Bounded<H, D> {
    type ControlledTx<'a, const N: usize, const R: usize, const W: usize> =
        Tx<'a, N, R, W, H, D, (), Held<C>>;

    fn begin_controlled<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::ControlledTx<'a, N, R, W>, Fault> {
        Tx::begin(store, scratch, ())
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::FixedFixture for Bounded<H, D> {
    type Instrumented<T: Observer> = Bounded<T, D>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N> {
        <Self as crate::model::SegmentFixture>::near_limit(initial)
    }
}

impl<H: Observer, D: Diagnostics> Rebase for Bounded<H, D> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        Self::check_segment(&store.cells, false)?;
        // All old snapshots are gone. Reset every lock word so even a
        // reader starting at clock zero can read every committed value.
        version::reset(&store.clock, 0);
        Self::reset_segment(&mut store.cells);
        Ok(())
    }
}

impl<H: Observer, D: Diagnostics> SegmentedRebase for Bounded<H, D> {
    fn fixed_word<const N: usize>(store: &mut Store<N>, slot: usize) -> Option<u32> {
        Some(atomic::load::<Native>(&store.cells.get(slot)?.value))
    }

    fn check_segment(cells: &[Cell], prepared: bool) -> Result<(), RebaseError> {
        for cell in cells {
            let word = version::load::<Native>(&cell.lock);
            if word & LOCKED != 0 {
                return Err(RebaseError::Locked);
            }
            if prepared && word != 0 {
                return Err(RebaseError::Mismatch);
            }
        }
        Ok(())
    }

    fn reset_segment(cells: &mut [Cell]) {
        for cell in cells {
            version::reset(&cell.lock, 0);
        }
    }
}

/// A fresh fixture with two reservations left for host conformance tests.
#[cfg(feature = "test-hooks")]
pub fn tl2_near_exhaustion<const N: usize>(initial: [u32; N]) -> Store<N> {
    Store {
        clock: AtomicVersion::new(MAX_VERSION - 2),
        cells: initial.map(Tl2::init_cell),
    }
}

/// A new orphaned lock for negative owner-side maintenance tests.
#[cfg(feature = "test-hooks")]
pub fn tl2_locked_cell(value: u32) -> Cell {
    Cell {
        value: AtomicU32::new(value),
        lock: AtomicVersion::new(LOCKED),
    }
}

/// A new fixed prefix with a nonzero clock and its last cell locked.
#[cfg(feature = "test-hooks")]
pub fn tl2_locked_prefix<const N: usize>(initial: [u32; N]) -> Store<N> {
    Store {
        clock: AtomicVersion::new(1),
        cells: core::array::from_fn(|i| Cell {
            value: AtomicU32::new(initial[i]),
            lock: AtomicVersion::new(2 | Version::from(i + 1 == N)),
        }),
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics> crate::model::SegmentFixture for Bounded<H, D> {
    fn near_limit<const N: usize>(initial: [u32; N]) -> Store<N> {
        tl2_near_exhaustion(initial)
    }

    fn fixed_image<const N: usize>(store: &Store<N>) -> (u64, [(u32, u64); N]) {
        (
            version::image(&store.clock),
            store.cells.each_ref().map(Self::cell_image),
        )
    }

    fn cell_image(cell: &Cell) -> (u32, u64) {
        (
            atomic::load::<Native>(&cell.value),
            version::image(&cell.lock),
        )
    }
}

impl<H: Observer, D: Diagnostics> SegmentedBackend for Bounded<H, D> {
    type Cell = Cell;
    fn init_cell(value: u32) -> Cell {
        Cell {
            value: AtomicU32::new(value),
            lock: AtomicVersion::new(0),
        }
    }
    fn into_value(cell: Cell) -> u32 {
        cell.value.into_inner()
    }

    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<Cell>> =
        Tx<'a, N, R, W, H, D, Segments<G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Cell>,
    >(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        Tx::begin(store, scratch, Segments(guard))
    }
}

impl<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Tx<'a, N, R, W, H, D, L, G>
{
    fn begin(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        layout: L,
    ) -> Result<Self, Fault> {
        // A forgotten SPI guard may have left entries for another store.
        scratch.counts.count(|d| &mut d.attempts);
        scratch.log.reset();
        Ok(Tx {
            control: G::default(),
            layout,
            store,
            scratch,
            rv: version::load::<H>(&store.clock),
            acquired: 0,
            access: Access::Ordinary,
            hook: PhantomData,
        })
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D, L: Layout<Cell>, G: Region>
    Tx<'_, N, R, W, H, D, L, G>
{
    fn rollback(&mut self) {
        for entry in self.scratch.log.writes().iter().take(self.acquired) {
            version::store::<H>(
                &self
                    .layout
                    .get(&self.store.cells, entry.slot)
                    .expect("acquired lock remains pinned")
                    .lock,
                entry.metadata,
            );
        }
        self.acquired = 0;
        self.scratch.log.reset();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D, L: Layout<Cell>, G: Region>
    Drop for Tx<'_, N, R, W, H, D, L, G>
{
    fn drop(&mut self) {
        self.rollback();
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Tx<'_, N, R, W, H, D, L, G>
{
    fn prepare(&mut self, limit: Version) -> Result<Version, Fault> {
        let Scratch { log, counts } = &mut *self.scratch;
        let writes = log.sorted_write_metadata();
        self.control.enter();
        for (slot, saved) in writes {
            let lock = &self.layout.get(&self.store.cells, slot)?.lock;
            *saved = acquire::<H>(lock, counts)?;
            self.acquired += 1;
        }

        let wv = reserve::<H>(&self.store.clock, limit, counts)?;
        counts.validation();
        if self.access.validate_pair(log, counts, |old, _| old)? {
            return Ok(wv << 1);
        }
        for read in log.reads() {
            counts.scan();
            counts.count(|d| &mut d.rechecked_versions);
            let word = version::load::<H>(&self.layout.get(&self.store.cells, read.slot)?.lock);
            let valid = if word & LOCKED == 0 {
                word == read.metadata
            } else {
                // All writes are now locked. Only our own locks can be
                // validated against the version saved just before the CAS.
                let writes = log.writes();
                writes
                    .binary_search_by_key(&read.slot, |entry| {
                        counts.scan();
                        entry.slot
                    })
                    .is_ok_and(|index| writes[index].metadata == read.metadata)
            };
            if !valid {
                return Err(Fault::Conflict(ConflictReason::Validation));
            }
        }
        Ok(wv << 1)
    }

    fn commit_with_limit(mut self, limit: Version) -> Result<(), Fault> {
        if self.scratch.log.writes().is_empty() {
            self.scratch.log.reset();
            return Ok(());
        }
        if let Err(fault) = self
            .prepare(limit)
            .and_then(|version| self.publish(version))
        {
            self.rollback();
            return Err(fault);
        }
        self.acquired = 0;
        self.scratch.log.reset();
        Ok(())
    }

    fn publish(&self, version: Version) -> Result<(), Fault> {
        // The log stays in lock order throughout both publication passes.
        let writes = self.scratch.log.writes();
        let pins = self
            .layout
            .destinations::<W, _>(&self.store.cells, writes)?;
        let cell = pins.lookup();
        for (i, entry) in writes.iter().enumerate() {
            atomic::store::<H>(&cell(i, entry.slot).value, entry.value);
        }
        for (i, entry) in writes.iter().enumerate() {
            version::store::<H>(&cell(i, entry.slot).lock, version);
        }
        Ok(())
    }
}

impl_log_access!(
    Tx<'_, N, R, W, H, D, L, G>,
    G: Region, H: Observer, D: Diagnostics, L: Layout<Cell>
);

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Tx<'_, N, R, W, H, D, L, G>
{
    #[inline]
    fn read_cell<const SINGLE: bool>(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.layout.get(&self.store.cells, slot)?;
        let Scratch { log, counts } = &mut *self.scratch;
        self.access
            .read::<SINGLE, N, _, _, _>(log, counts, slot, || {
                sample::<H>(slot, &cell.value, &cell.lock, self.rv)
            })
    }

    #[inline]
    fn write_cell<const SINGLE: bool>(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.layout.get(&self.store.cells, slot)?;
        let Scratch { log, counts, .. } = &mut *self.scratch;
        self.access
            .write::<SINGLE, _, _, _>(log, counts, slot, value)
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    L: Layout<Cell>,
    G: Region,
> Attempt for Tx<'_, N, R, W, H, D, L, G>
{
    #[inline]
    fn begin_read_only(&mut self, elide_log: bool) {
        if !L::SEGMENTED {
            self.access
                .select(&self.scratch.log, &mut self.scratch.counts, elide_log);
        }
    }

    #[inline]
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.read_cell::<false>(slot)
    }
    #[inline]
    fn read_single(&mut self, slot: usize) -> Result<u32, Fault> {
        self.scratch.counts.count(|d| &mut d.single_read_hints);
        self.read_cell::<true>(slot)
    }
    #[inline]
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.write_cell::<false>(slot, value)
    }
    #[inline]
    fn write_after_single(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.scratch.counts.count(|d| &mut d.single_write_hints);
        self.write_cell::<true>(slot, value)
    }

    fn commit(self) -> Result<(), Fault> {
        let limit = MAX_VERSION;
        #[cfg(any(test, feature = "test-hooks"))]
        let limit = version::limit::<H>(limit);
        self.commit_with_limit(limit)
    }

    fn abort(mut self) {
        self.rollback();
    }
}

#[cfg(test)]
#[path = "tl2/tests.rs"]
mod tests;
