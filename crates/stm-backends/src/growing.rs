//! SS-STM with caller-owned, randomly accessible logs. The logical slots and
//! physical versions share storage but have independent active prefixes.
//! A per-cell map is the special case where their lengths always agree.

use super::{
    ss_stm::{Backoff, History},
    version,
    version_groups::{Cell, Store},
};
use crate::atomic::{self, Native, Observer};
use crate::diagnostics::{Counts, Diagnostics};
use crate::layout::{Layout, Segments};
use core::marker::PhantomData;
use stm_spi::{
    Attempt, AttemptAccess, AttemptLog, AttemptOutcome, Backend, BranchWrites, ConflictReason,
    Counters, Fault, GrowingBackend, LogFamily, LogGrowth, LogGrowthError, LogSide, LogStorage,
    LogUsage, Rebase, RebaseError, SegmentGuard, SegmentedBackend, SegmentedRebase, VersionGroups,
};

/// Use the version stored at each logical slot.
pub struct IndividualVersions;
impl VersionGroups for IndividualVersions {}

/// 64-bit SS-STM with inline log entries and optional growth between runs.
/// Segmented writes need a guard providing `SegmentGuard::with_segments`.
/// No storage is allocated during construction, execution or publication.
pub type Growing<P, M = IndividualVersions> = Engine<Native, M, P, ()>;

/// Count CAS attempts, log inspections and validation work on the same path.
pub type GrowingWithCounters<P, M = IndividualVersions> = Engine<Native, M, P, Counts<(), 1>>;

#[doc(hidden)]
pub struct Engine<H, M, P, D>(PhantomData<(H, M, P, D)>);

const LOCKED: u64 = 1;
// Neither sentinel can be an unlocked version. COVERED marks observations
// transferred to the lock plan. BLIND requests a sample at acquisition.
const COVERED: u64 = 1;
const BLIND: u64 = u64::MAX;

#[derive(Clone, Copy, Default)]
struct Version {
    head: usize,
    old: u64,
}

#[derive(Clone, Copy, Default)]
struct Write {
    slot: usize,
    value: u32,
}

pub struct Scratch<const R: usize, const W: usize, P: LogFamily, D> {
    counts: D,
    history: History,
    conflict: usize,
    cap: (usize, usize),
    peak: LogUsage,
    reads: P::Log<(usize, Version), R>,
    writes: P::Log<(Write, Version), W>,
}

pub struct Tx<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    P: LogFamily,
    D: Diagnostics,
    L: Layout<Cell> = (),
> {
    layout: L,
    store: &'a Store<N, M>,
    scratch: &'a mut Scratch<R, W, P, D>,
    observer: PhantomData<H>,
    read_len: usize,
    group_len: usize,
    write_len: usize,
    seen_slots: u64,
    seen_groups: u64,
    seen_writes: u64,
}

const fn individual<M: VersionGroups>() -> bool {
    M::FIXED.is_empty() && M::FAMILIES.is_empty() && M::NODE_HEADS.is_empty()
}

impl<H: Observer, M: VersionGroups, P: LogFamily, D: Diagnostics> Backend for Engine<H, M, P, D> {
    const ID: &'static str = if individual::<M>() {
        backend_id!("ss-stm-growing", u64, D::ENABLED)
    } else {
        backend_id!("ss-stm-growing-grouped", u64, D::ENABLED)
    };
    const RETRY_BACKOFF: bool = true;
    type Store<const N: usize> = Store<N, M>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, P, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, M, P, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        Store::new(initial)
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        store.cells.map(Self::into_value)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        Scratch {
            counts: D::default(),
            history: History::default(),
            conflict: usize::MAX,
            cap: (R, W),
            peak: LogUsage::default(),
            reads: P::Log::new(),
            writes: P::Log::new(),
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
        scratch: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        scratch.counts.take()
    }

    fn record_attempt<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
        outcome: AttemptOutcome,
    ) {
        scratch.history.record(outcome);
    }

    fn retry_backoff<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
        reason: ConflictReason,
        conflicts: u32,
    ) {
        for _ in 0..scratch.history.spins(reason, conflicts) {
            core::hint::spin_loop();
        }
    }

    fn last_conflict_slot<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
    ) -> Option<usize> {
        (scratch.conflict != usize::MAX).then_some(scratch.conflict)
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        Ok(Tx::begin(store, scratch, ()))
    }
}

impl<H: Observer, M: VersionGroups, P: LogFamily, D: Diagnostics> GrowingBackend
    for Engine<H, M, P, D>
{
    fn log_capacity<const R: usize, const W: usize>(cx: &Self::Scratch<R, W>) -> (usize, usize) {
        (cx.reads.capacity(), cx.writes.capacity())
    }

    fn log_bytes<const R: usize, const W: usize>(cx: &Self::Scratch<R, W>) -> usize {
        cx.reads
            .allocated_bytes()
            .saturating_add(cx.writes.allocated_bytes())
    }

    fn grow_log<const R: usize, const W: usize>(
        cx: &mut Self::Scratch<R, W>,
        side: LogSide,
        max_entries: usize,
        max_blocks: usize,
        available_bytes: usize,
    ) -> Result<LogGrowth, LogGrowthError> {
        let growth = match side {
            LogSide::Read => cx.reads.grow(max_entries, max_blocks, available_bytes),
            LogSide::Write => cx.writes.grow(max_entries, max_blocks, available_bytes),
        }?;
        cx.cap = Self::log_capacity(cx);
        Ok(growth)
    }

    fn release_logs<const R: usize, const W: usize>(cx: &mut Self::Scratch<R, W>) {
        cx.reads.release();
        cx.writes.release();
        cx.cap = (R, W);
    }

    fn start_log_run<const R: usize, const W: usize>(
        cx: &mut Self::Scratch<R, W>,
        cap: (usize, usize),
    ) {
        let (reads, writes) = Self::log_capacity(cx);
        cx.cap = (cap.0.min(reads), cap.1.min(writes));
        cx.peak = LogUsage::default();
    }

    fn log_usage<const R: usize, const W: usize>(cx: &Self::Scratch<R, W>) -> LogUsage {
        cx.peak
    }
}

impl<H: Observer, M: VersionGroups, P: LogFamily, D: Diagnostics> SegmentedBackend
    for Engine<H, M, P, D>
{
    const NEEDS_PINNED_SEGMENTS: bool = true;
    type Cell = Cell;
    fn init_cell(value: u32) -> Cell {
        Cell::new(value)
    }

    fn into_value(cell: Cell) -> u32 {
        cell.value.into_inner()
    }

    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<Cell>> =
        Tx<'a, N, R, W, H, M, P, D, Segments<G>>;

    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Cell>,
    >(
        store: &'a Store<N, M>,
        scratch: &'a mut Scratch<R, W, P, D>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        Ok(Tx::begin(store, scratch, Segments(guard)))
    }
}

impl<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    P: LogFamily,
    D: Diagnostics,
    L: Layout<Cell>,
> Tx<'a, N, R, W, H, M, P, D, L>
{
    fn begin(store: &'a Store<N, M>, scratch: &'a mut Scratch<R, W, P, D>, layout: L) -> Self {
        scratch.counts.count(|d| &mut d.attempts);
        scratch.conflict = usize::MAX;
        Self {
            layout,
            store,
            scratch,
            observer: PhantomData,
            read_len: 0,
            group_len: 0,
            write_len: 0,
            seen_slots: 0,
            seen_groups: 0,
            seen_writes: 0,
        }
    }
}

impl<H: Observer, M: VersionGroups, P: LogFamily, D: Diagnostics> Rebase for Engine<H, M, P, D> {
    fn rebase<const N: usize>(store: &mut Self::Store<N>) -> Result<(), RebaseError> {
        Self::check_segment(&store.cells, false)?;
        Self::reset_segment(&mut store.cells);
        Ok(())
    }
}

impl<H: Observer, M: VersionGroups, P: LogFamily, D: Diagnostics> SegmentedRebase
    for Engine<H, M, P, D>
{
    fn fixed_word<const N: usize>(store: &mut Store<N, M>, slot: usize) -> Option<u32> {
        Some(atomic::load::<Native>(&store.cells.get(slot)?.value))
    }

    fn check_segment(cells: &[Cell], prepared: bool) -> Result<(), RebaseError> {
        // Include unused words. Any physical slot can be a head, and no
        // metadata may change on an unsuccessful exclusive reset.
        for cell in cells {
            let word = version::load::<Native>(&cell.version);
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
            version::reset(&cell.version, 0);
        }
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, M: VersionGroups, P: LogFamily, D: Diagnostics> crate::model::FixedFixture
    for Engine<H, M, P, D>
{
    type Instrumented<T: Observer> = Engine<T, M, P, D>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        let store = Self::init(initial);
        for cell in &store.cells {
            version::reset(&cell.version, u64::MAX - 5);
        }
        store
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, M: VersionGroups, P: LogFamily, D: Diagnostics> crate::model::SegmentFixture
    for Engine<H, M, P, D>
{
    fn near_limit<const N: usize>(initial: [u32; N]) -> Store<N, M> {
        <Self as crate::model::FixedFixture>::near_boundary(initial)
    }

    fn fixed_image<const N: usize>(store: &Store<N, M>) -> (u64, [(u32, u64); N]) {
        (0, store.cells.each_ref().map(Self::cell_image))
    }

    fn cell_image(cell: &Cell) -> (u32, u64) {
        (
            atomic::load::<Native>(&cell.value),
            version::image(&cell.version),
        )
    }
}

#[inline]
fn bit(slot: usize) -> u64 {
    1u64.wrapping_shl(slot as u32)
}

impl<const R: usize, const W: usize, P: LogFamily, D: Diagnostics> Scratch<R, W, P, D> {
    // The active lengths never exceed cap, which is bounded by each log's
    // actual capacity. LogStorage guarantees stable access to these slots.
    fn read_entry(&self, i: usize) -> &(usize, Version) {
        self.reads.get(i).expect("active read")
    }

    fn write_entry(&self, i: usize) -> &(Write, Version) {
        self.writes.get(i).expect("active write")
    }

    fn write_mut(&mut self, i: usize) -> &mut (Write, Version) {
        self.writes.get_mut(i).expect("reserved write")
    }

    fn conflict(&mut self, head: usize, reason: ConflictReason) -> Fault {
        self.conflict = head;
        Fault::Conflict(reason)
    }

    fn validate<H: Observer>(
        &mut self,
        layout: &impl Layout<Cell>,
        fixed: &[Cell],
        group_len: usize,
        reason: ConflictReason,
    ) -> Result<(), Fault> {
        self.counts.validation();
        for i in 0..group_len {
            self.counts.scan();
            let Version { head, old } = self.read_entry(i).1;
            if old == COVERED {
                continue;
            }
            self.counts.count(|d| &mut d.rechecked_versions);
            if version::load::<H>(&layout.get(fixed, head)?.version) != old {
                return Err(self.conflict(head, reason));
            }
        }
        Ok(())
    }

    fn group(&mut self, head: usize, seen: u64, len: usize) -> Option<usize> {
        if seen & bit(head) == 0 {
            return None;
        }
        (0..len).find(|&i| {
            self.counts.scan();
            self.read_entry(i).1.head == head
        })
    }

    fn pending(&mut self, slot: usize, seen: u64, len: usize) -> Option<usize> {
        if seen & bit(slot) == 0 {
            return None;
        }
        (0..len).find(|&i| {
            self.counts.scan();
            self.write_entry(i).0.slot == slot
        })
    }

    // Swap only the lock column. Logical writes stay in insertion order.
    fn swap_locks(&mut self, a: usize, b: usize) {
        let left = self.write_entry(a).1;
        self.write_mut(a).1 = self.write_entry(b).1;
        self.write_mut(b).1 = left;
    }

    fn sift_down(&mut self, mut root: usize, end: usize) {
        // This bound guarantees both child computations fit in usize.
        while root < end / 2 {
            let mut child = 2 * root + 1;
            if child + 1 < end
                && self.write_entry(child).1.head < self.write_entry(child + 1).1.head
            {
                child += 1;
            }
            if self.write_entry(root).1.head >= self.write_entry(child).1.head {
                break;
            }
            self.swap_locks(root, child);
            root = child;
        }
    }

    fn sort_locks(&mut self, len: usize) {
        for root in (0..len / 2).rev() {
            self.sift_down(root, len);
        }
        for end in (1..len).rev() {
            self.swap_locks(0, end);
            self.sift_down(0, end);
        }
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    P: LogFamily,
    D: Diagnostics,
    L: Layout<Cell>,
> Tx<'_, N, R, W, H, M, P, D, L>
{
    fn plan_writes(&mut self) -> usize {
        let cx = &mut *self.scratch;
        cx.sort_locks(self.write_len);
        let mut count = 0;
        for i in 0..self.write_len {
            let mut lock = cx.write_entry(i).1;
            if count != 0 && cx.write_entry(count - 1).1.head == lock.head {
                continue;
            }
            // An identity map already recorded the read index on append.
            // Otherwise another member may have been read after this write.
            let index = if individual::<M>() {
                (lock.old != BLIND).then_some(lock.old as usize)
            } else {
                cx.group(lock.head, self.seen_groups, self.group_len)
            };
            if let Some(i) = index {
                let group = &mut cx.reads.get_mut(i).expect("active group").1;
                lock.old = core::mem::replace(&mut group.old, COVERED);
            }
            // Compaction never overwrites an unvisited candidate.
            cx.write_mut(count).1 = lock;
            count += 1;
        }
        cx.peak.locks = cx.peak.locks.max(count);
        count
    }
}

// Resolve and check the entire write and release plan before the first
// lock. Publication uses only these pinned slices and trusted log entries.
struct Destinations<'a> {
    fixed: &'a [Cell],
    segments: &'a [&'a [Cell]],
    width: usize,
}

impl Destinations<'_> {
    fn get(&self, slot: usize) -> Option<&Cell> {
        if slot < self.fixed.len() {
            return self.fixed.get(slot);
        }
        let offset = slot - self.fixed.len();
        self.segments
            .get(offset.checked_div(self.width)?)?
            .get(offset % self.width)
    }

    fn pinned(&self, slot: usize) -> &Cell {
        self.get(slot).expect("prechecked destination")
    }
}

struct Locks<'a, const R: usize, const W: usize, H: Observer, P: LogFamily, D: Diagnostics> {
    cells: Destinations<'a>,
    cx: &'a mut Scratch<R, W, P, D>,
    acquired: usize,
    observer: PhantomData<H>,
}

impl<const R: usize, const W: usize, H: Observer, P: LogFamily, D: Diagnostics>
    Locks<'_, R, W, H, P, D>
{
    fn acquire(&mut self, i: usize) -> Result<(), Fault> {
        let Version { head, mut old } = self.cx.write_entry(i).1;
        let word = &self.cells.pinned(head).version;
        if old == BLIND {
            old = version::load::<H>(word);
            if old & LOCKED != 0 {
                return Err(self.cx.conflict(head, ConflictReason::WriteLock));
            }
            self.cx.write_mut(i).1.old = old;
        }
        self.cx.counts.cas();
        if version::cas::<H>(word, old, old | LOCKED).is_err() {
            return Err(self.cx.conflict(head, ConflictReason::WriteLock));
        }
        self.acquired += 1;
        let limit = u64::MAX - 1;
        #[cfg(any(test, feature = "test-hooks"))]
        let limit = version::limit::<H>(limit);
        if old.checked_add(2).is_none_or(|next| next > limit) {
            return Err(Fault::VersionExhausted);
        }
        Ok(())
    }

    fn publish(
        mut self,
        layout: &impl Layout<Cell>,
        writes: usize,
        locks: usize,
        groups: usize,
    ) -> Result<(), Fault> {
        for i in 0..writes {
            self.cells
                .get(self.cx.write_entry(i).0.slot)
                .ok_or(Fault::OutOfBounds)?;
        }
        for i in 0..locks {
            self.cells
                .get(self.cx.write_entry(i).1.head)
                .ok_or(Fault::OutOfBounds)?;
        }
        for i in 0..locks {
            self.acquire(i)?;
        }
        // Covered groups matched at CAS. The others must still span the
        // start of this final validation with every destination locked.
        self.cx
            .validate::<H>(layout, self.cells.fixed, groups, ConflictReason::Validation)?;
        for i in 0..writes {
            let Write { slot, value } = self.cx.write_entry(i).0;
            atomic::store::<H>(&self.cells.pinned(slot).value, value);
        }
        for i in 0..locks {
            let Version { head, old } = self.cx.write_entry(i).1;
            version::store::<H>(&self.cells.pinned(head).version, old + 2);
        }
        self.acquired = 0;
        Ok(())
    }
}

impl<const R: usize, const W: usize, H: Observer, P: LogFamily, D: Diagnostics> Drop
    for Locks<'_, R, W, H, P, D>
{
    fn drop(&mut self) {
        for i in 0..self.acquired {
            let Version { head, old } = self.cx.write_entry(i).1;
            version::store::<H>(&self.cells.pinned(head).version, old);
        }
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    P: LogFamily,
    D: Diagnostics,
    L: Layout<Cell>,
> Attempt for Tx<'_, N, R, W, H, M, P, D, L>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.layout.get(&self.store.cells, slot)?;
        let cx = &mut *self.scratch;
        if let Some(i) = cx.pending(slot, self.seen_writes, self.write_len) {
            return Ok(cx.write_entry(i).0.value);
        }
        let duplicate = if self.seen_slots & bit(slot) == 0 {
            None
        } else {
            (0..self.read_len).find(|&i| {
                cx.counts.scan();
                cx.read_entry(i).0 == slot
            })
        };
        if duplicate.is_none() && self.read_len >= cx.cap.0 {
            return Err(Fault::ReadFull);
        }
        let head = self.store.head(slot);
        let other = (head != slot)
            .then(|| self.layout.get(&self.store.cells, head))
            .transpose()?;
        let word = &other.as_deref().unwrap_or(&cell).version;
        let prior = if individual::<M>() {
            duplicate
        } else {
            cx.group(head, self.seen_groups, self.group_len)
        };
        // Extend the common snapshot to this sample only after validating
        // all prior groups. Repeated reads and siblings keep the first sample.
        let old = if let Some(i) = prior {
            cx.read_entry(i).1.old
        } else {
            let sample = version::load::<H>(word);
            cx.validate::<H>(
                &self.layout,
                &self.store.cells,
                self.group_len,
                ConflictReason::Read,
            )?;
            sample
        };
        if old & LOCKED != 0 {
            return Err(cx.conflict(head, ConflictReason::Read));
        }
        let value = atomic::candidate::<H>(slot, &cell.value);
        if version::load::<H>(word) != old {
            return Err(cx.conflict(head, ConflictReason::Read));
        }
        if prior.is_none() {
            cx.reads.get_mut(self.group_len).expect("reserved group").1 = Version { head, old };
            self.group_len += 1;
            self.seen_groups |= bit(head);
            cx.peak.groups = cx.peak.groups.max(self.group_len);
        }
        if duplicate.is_none() {
            cx.reads.get_mut(self.read_len).expect("reserved read").0 = slot;
            self.read_len += 1;
            self.seen_slots |= bit(slot);
            cx.peak.reads = cx.peak.reads.max(self.read_len);
            cx.counts.count(|d| &mut d.read_registrations);
        }
        Ok(value)
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.layout.get(&self.store.cells, slot)?;
        let cx = &mut *self.scratch;
        if let Some(i) = cx.pending(slot, self.seen_writes, self.write_len) {
            cx.write_mut(i).0.value = value;
            return Ok(());
        }
        if self.write_len >= cx.cap.1 {
            return Err(Fault::WriteFull);
        }
        let head = self.store.head(slot);
        // With one version per cell no later shared read of this slot can
        // occur while this write remains pending. Link it before sorting.
        let old = if individual::<M>() {
            cx.group(head, self.seen_groups, self.group_len)
                .map_or(BLIND, |i| i as u64)
        } else {
            BLIND
        };
        // Both columns use write_len until preparation. Appending after a
        // branch restore replaces the abandoned lock candidate as well.
        *cx.write_mut(self.write_len) = (Write { slot, value }, Version { head, old });
        self.write_len += 1;
        self.seen_writes |= bit(slot);
        cx.peak.writes = cx.peak.writes.max(self.write_len);
        Ok(())
    }

    fn commit(mut self) -> Result<(), Fault> {
        if self.write_len == 0 {
            return Ok(());
        }
        let locks = self.plan_writes();
        let segmented =
            L::SEGMENTED && (0..self.write_len).any(|i| self.scratch.write_entry(i).0.slot >= N);
        let mut publish = |segments: &[&[Cell]], width| {
            Locks::<_, _, H, _, _> {
                cells: Destinations {
                    fixed: &self.store.cells,
                    segments,
                    width,
                },
                cx: self.scratch,
                acquired: 0,
                observer: PhantomData,
            }
            .publish(&self.layout, self.write_len, locks, self.group_len)
        };
        if segmented {
            self.layout
                .with_segments(publish)
                .ok_or(Fault::OutOfBounds)?
        } else {
            publish(&[], 0)
        }
    }

    fn abort(self) {}
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    P: LogFamily,
    D: Diagnostics,
    L: Layout<Cell>,
> AttemptAccess for Tx<'_, N, R, W, H, M, P, D, L>
{
    fn read_slot(&self, index: usize) -> Option<usize> {
        (index < self.read_len).then(|| self.scratch.read_entry(index).0)
    }
    fn write_slot(&self, index: usize) -> Option<usize> {
        (index < self.write_len).then(|| self.scratch.write_entry(index).0.slot)
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    P: LogFamily,
    D: Diagnostics,
    L: Layout<Cell>,
> AttemptLog for Tx<'_, N, R, W, H, M, P, D, L>
{
    fn read_count(&self) -> usize {
        self.read_len
    }
    fn write_count(&self) -> usize {
        self.write_len
    }
    fn access(&self) -> Option<&(impl AttemptAccess + ?Sized)> {
        Some(self)
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    P: LogFamily,
    D: Diagnostics,
    L: Layout<Cell>,
> BranchWrites for Tx<'_, N, R, W, H, M, P, D, L>
{
    fn save_writes(&self, dst: &mut [u32]) -> Option<usize> {
        let dst = dst.get_mut(..self.write_len)?;
        for (i, value) in dst.iter_mut().enumerate() {
            *value = self.scratch.write_entry(i).0.value;
        }
        Some(self.write_len)
    }

    fn restore_writes(&mut self, saved: &[u32]) -> bool {
        if saved.len() > self.write_len {
            return false;
        }
        for (i, &value) in saved.iter().enumerate() {
            self.scratch.write_mut(i).0.value = value;
        }
        self.write_len = saved.len();
        true
    }
}

#[cfg(test)]
#[path = "growing/tests.rs"]
mod tests;
