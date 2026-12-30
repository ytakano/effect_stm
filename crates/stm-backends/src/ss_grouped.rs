//! Fixed groups of logical cells share one versioned lock. A store's type
//! fixes its map for its entire lifetime, including maintenance and tests.
//! Logical logs retain distinct slots even when their observations share a
//! version. Only the group directory participates in revalidation.

use super::{
    ss_stm::{Backoff, History},
    version::{self, AtomicVersion},
};
use crate::atomic::{self, Native, Observer};
use crate::diagnostics::{Counts, Diagnostics};
use crate::layout::{Destinations, Layout, Segments, Slot};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{
    Attempt, AttemptAccess, AttemptLog, AttemptOutcome, Backend, BranchWrites, ConflictReason,
    Counters, Fault, Rebase, RebaseError, SegmentGuard, SegmentedBackend, SegmentedRebase,
    VersionGroups,
};

const LOCKED: u64 = 1;
const UNASSIGNED: u32 = u32::MAX;

/// Fixed and segmented SS-STM using one 64-bit versioned lock per group in `M`.
/// Values and logical log capacities remain per slot. Each group advances
/// once per commit affecting it, even on partial or unchanged writes.
/// Uses direct-read hints and the same retry backoff as [`crate::SsStm`].
pub type GroupedSsStm<M> = Engine<Native, M, ()>;

/// Also count CAS attempts, validation passes (one per unhinted new group and
/// one for final validation on updates), and log entries inspected during
/// lookups and validation.
pub type GroupedSsStmWithCounters<M> = Engine<Native, M, Counts>;

#[doc(hidden)]
pub struct Engine<H, M, D>(PhantomData<(H, M, D)>);

#[repr(C)]
pub struct Cell {
    version: AtomicVersion,
    value: AtomicU32,
    // Initialized before sharing. Uses the padding after the 32-bit value.
    head: u32,
}

pub struct Store<const N: usize, M> {
    cells: [Cell; N],
    // Distinguish simultaneously live zero-cell stores.
    _identity: u8,
    // Keep the map invariant even for marker types with subtyping.
    map: PhantomData<fn(M) -> M>,
}

impl<const N: usize, M: VersionGroups> Store<N, M> {
    fn assign_heads(&mut self) {
        // Reserve the sentinel even for explicit self assignments. If the
        // indices cannot fit, the fixed prefix keeps the identity mapping.
        if N > u32::MAX as usize {
            return;
        }
        for &(slot, head) in M::FIXED {
            if head < N
                && let Some(cell) = self.cells.get_mut(slot)
                && cell.head == UNASSIGNED
            {
                cell.head = head as u32;
            }
        }
        for family in M::FAMILIES {
            for row in 0..family.rows.min(N) {
                let mut head = UNASSIGNED;
                for &(base, stride) in family.columns {
                    let Some(slot) = row.checked_mul(stride).and_then(|i| base.checked_add(i))
                    else {
                        continue;
                    };
                    if let Some(cell) = self.cells.get_mut(slot)
                        && cell.head == UNASSIGNED
                    {
                        if head == UNASSIGNED {
                            head = slot as u32;
                        }
                        cell.head = head;
                    }
                }
            }
        }
    }

    // The caller has checked the logical slot. Read exactly one physical
    // head, even for cyclic or overlapping descriptions.
    #[inline]
    fn head(&self, slot: usize) -> usize {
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

#[derive(Clone, Copy, Default)]
struct Observation {
    head: usize,
    old: u64,
}

#[derive(Clone, Copy, Default)]
struct Write {
    slot: usize,
    value: u32,
    // Side table in the 64-bit layout's padding. After planning, the i-th
    // entry maps lock i to a value pin, independent of this write's slot.
    release: u32,
}

// Only even versions enter the read log. During commit preparation we can
// replace an observation with COVERED when moving its version to the lock
// plan. A BLIND lock has no observation and samples its version at acquisition.
const COVERED: u64 = 1;
const BLIND: u64 = u64::MAX;

#[derive(Clone, Copy, Default)]
struct Lock {
    head: usize,
    old: u64,
}

impl Slot for Write {
    fn slot(&self) -> usize {
        self.slot
    }
}

impl Slot for Lock {
    fn slot(&self) -> usize {
        self.head
    }
}

pub struct Scratch<const R: usize, const W: usize, D> {
    counts: D,
    history: History,
    conflict: usize,
    reads: [usize; R],
    groups: [Observation; R],
    writes: [Write; W],
    locks: [Lock; W],
}

pub struct Tx<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    D: Diagnostics,
    L: Layout<Cell> = (),
> {
    layout: L,
    store: &'a Store<N, M>,
    scratch: &'a mut Scratch<R, W, D>,
    observer: PhantomData<H>,
    read_len: usize,
    group_len: usize,
    write_len: usize,
    #[cfg(test)]
    used_single: bool,
    seen_slots: u64,
    seen_groups: u64,
    seen_writes: u64,
    // While hints remain, group_len <= read_len <= next_hint < hint_end.
    // Both logs store unused hints in [next_hint, hint_end). Consuming a
    // pending write, repeat or sibling can leave gaps before that range.
    next_hint: usize,
    hint_end: usize,
    // Only this prefix of the sorted lock plan belongs to the live guard.
    acquired: usize,
}

impl<H: Observer, M: VersionGroups, D: Diagnostics> Backend for Engine<H, M, D> {
    const ID: &'static str = backend_id!("ss-stm-grouped", u64, D::ENABLED);
    const PREFETCH_READS: bool = true;
    const RETRY_BACKOFF: bool = true;
    type Store<const N: usize> = Store<N, M>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, M, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        let mut store = Store {
            cells: initial.map(Self::init_cell),
            _identity: 0,
            map: PhantomData,
        };
        store.assign_heads();
        store
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        store.cells.map(Self::into_value)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        Scratch {
            counts: D::default(),
            history: History::default(),
            conflict: usize::MAX,
            reads: [0; R],
            groups: [Observation::default(); R],
            writes: [Write::default(); W],
            locks: [Lock::default(); W],
        }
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

impl<H: Observer, M: VersionGroups, D: Diagnostics> SegmentedBackend for Engine<H, M, D> {
    type Cell = Cell;
    fn init_cell(value: u32) -> Cell {
        Cell {
            value: AtomicU32::new(value),
            version: AtomicVersion::new(0),
            head: UNASSIGNED,
        }
    }

    fn into_value(cell: Cell) -> u32 {
        cell.value.into_inner()
    }

    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<Cell>> =
        Tx<'a, N, R, W, H, M, D, Segments<G>>;

    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Cell>,
    >(
        store: &'a Store<N, M>,
        scratch: &'a mut Scratch<R, W, D>,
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
    D: Diagnostics,
    L: Layout<Cell>,
> Tx<'a, N, R, W, H, M, D, L>
{
    fn begin(store: &'a Store<N, M>, scratch: &'a mut Scratch<R, W, D>, layout: L) -> Self {
        scratch.conflict = usize::MAX;
        Self {
            layout,
            store,
            scratch,
            observer: PhantomData,
            read_len: 0,
            group_len: 0,
            write_len: 0,
            #[cfg(test)]
            used_single: false,
            seen_slots: 0,
            seen_groups: 0,
            seen_writes: 0,
            next_hint: 0,
            hint_end: 0,
            acquired: 0,
        }
    }
}

impl<H: Observer, M: VersionGroups, D: Diagnostics> Rebase for Engine<H, M, D> {
    fn rebase<const N: usize>(store: &mut Self::Store<N>) -> Result<(), RebaseError> {
        Self::check_segment(&store.cells, false)?;
        Self::reset_segment(&mut store.cells);
        Ok(())
    }
}

impl<H: Observer, M: VersionGroups, D: Diagnostics> SegmentedRebase for Engine<H, M, D> {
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
impl<H: Observer, M: VersionGroups, D: Diagnostics> crate::model::FixedFixture for Engine<H, M, D> {
    type Instrumented<T: Observer> = Engine<T, M, D>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        let store = Self::init(initial);
        for cell in &store.cells {
            version::reset(&cell.version, u64::MAX - 5);
        }
        store
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, M: VersionGroups, D: Diagnostics> crate::model::SegmentFixture
    for Engine<H, M, D>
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

impl<const R: usize, const W: usize, D: Diagnostics> Scratch<R, W, D> {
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
        for entry in &self.groups[..group_len] {
            self.counts.scan();
            if entry.old != COVERED
                && version::load::<H>(&layout.get(fixed, entry.head)?.version) != entry.old
            {
                return Err(self.conflict(entry.head, reason));
            }
        }
        Ok(())
    }

    // A clear bit proves absence. Collisions and writes discarded by a
    // branch restore may leave extra bits, so check the active prefix.
    #[inline]
    fn pending(&mut self, slot: usize, seen_writes: u64, write_len: usize) -> Option<&mut Write> {
        if seen_writes & bit(slot) == 0 {
            return None;
        }
        self.writes[..write_len].iter_mut().find(|write| {
            self.counts.scan();
            write.slot == slot
        })
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    D: Diagnostics,
    L: Layout<Cell>,
> Tx<'_, N, R, W, H, M, D, L>
{
    // Finish every log search before the first CAS. Link by group at
    // commit, since a read of a sibling may follow a buffered blind write.
    fn plan_writes(&mut self) -> (usize, bool) {
        let scratch = &mut *self.scratch;
        let locks = &mut scratch.locks[..self.write_len];
        locks.sort_unstable_by_key(|lock| lock.head);
        let mut len = 0usize;
        let mut mapped = 0usize;
        for index in 0..locks.len() {
            let mut lock = locks[index];
            let duplicate = len != 0 && locks[len - 1].head == lock.head;
            if L::SEGMENTED && lock.old != BLIND {
                // The unstable sort can put the head after a sibling. The
                // group still owns exactly one position in the release log.
                scratch.writes[len - usize::from(duplicate)].release = lock.old as u32;
                mapped += 1;
                lock.old = BLIND;
            }
            if duplicate {
                continue;
            }
            if self.seen_groups & bit(lock.head) != 0
                && let Some(group) = scratch.groups[..self.group_len].iter_mut().find(|group| {
                    scratch.counts.scan();
                    group.head == lock.head
                })
            {
                lock.old = core::mem::replace(&mut group.old, COVERED);
            }
            // Compaction never overwrites an unvisited entry (len <= index).
            locks[len] = lock;
            len += 1;
        }
        // Writes have distinct slots. A head can therefore contribute at
        // most one pin, and equality proves every release index was set.
        (len, mapped == len)
    }

    fn acquire(&mut self, index: usize) -> Result<(), Fault> {
        let Lock { head, mut old } = self.scratch.locks[index];
        let word = &self.layout.get(&self.store.cells, head)?.version;
        if old == BLIND {
            old = version::load::<H>(word);
            if old & LOCKED != 0 {
                return Err(self.scratch.conflict(head, ConflictReason::WriteLock));
            }
            self.scratch.locks[index].old = old;
        }
        self.scratch.counts.cas();
        if version::cas::<H>(word, old, old | LOCKED).is_err() {
            return Err(self.scratch.conflict(head, ConflictReason::WriteLock));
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

    fn rollback(&mut self) {
        for lock in &self.scratch.locks[..self.acquired] {
            // SegmentGuard guarantees stable lookup through cleanup.
            let cell = self
                .layout
                .get(&self.store.cells, lock.head)
                .expect("acquired lock remains pinned");
            version::store::<H>(&cell.version, lock.old);
        }
        self.acquired = 0;
    }

    fn prepare(&mut self) -> Result<bool, Fault> {
        let (count, mapped) = self.plan_writes();
        for index in 0..count {
            self.acquire(index)?;
        }
        // All covered observations were checked by the successful CASes.
        // Other observations must span this instant with all locks held.
        self.scratch.validate::<H>(
            &self.layout,
            &self.store.cells,
            self.group_len,
            ConflictReason::Validation,
        )?;
        Ok(mapped)
    }

    // Keep the two full arrays out of the common segmented frame. Fixed
    // stores can still inline the ordinary slice-based publication.
    #[inline(never)]
    fn publish_segmented_fallback(&mut self) -> Result<(), Fault> {
        self.publish_separate()
    }

    #[inline]
    fn publish_separate(&mut self) -> Result<(), Fault> {
        // A head need not be a write destination. Resolve both logs and
        // finish all guard lookups and dereferences before publication.
        let writes = &self.scratch.writes[..self.write_len];
        let locks = &self.scratch.locks[..self.acquired];
        let values = self
            .layout
            .destinations::<W, _>(&self.store.cells, writes)?;
        let heads = self.layout.destinations::<W, _>(&self.store.cells, locks)?;
        let value = values.lookup();
        let head = heads.lookup();
        for (i, write) in writes.iter().enumerate() {
            atomic::store::<H>(&value(i, write.slot).value, write.value);
        }
        for (i, lock) in locks.iter().enumerate() {
            version::store::<H>(&head(i, lock.head).version, lock.old + 2);
        }
        self.acquired = 0;
        Ok(())
    }

    // Give short logs a bounded frame even when the transaction reserves
    // a large worst-case W. Both call sites establish write_len <= PINS.
    #[inline(never)]
    fn publish_mapped<const PINS: usize>(&mut self) -> Result<(), Fault> {
        debug_assert!(self.write_len <= PINS);
        let writes = &self.scratch.writes[..self.write_len];
        let locks = &self.scratch.locks[..self.acquired];
        let pins = self
            .layout
            .destinations::<PINS, _>(&self.store.cells, writes)?;
        // Materialize all references before any store, including Deref
        // calls on pins supplied by an external segment owner.
        let cell = pins.lookup();
        for (i, write) in writes.iter().enumerate() {
            atomic::store::<H>(&cell(i, write.slot).value, write.value);
        }
        for (lock, index) in locks.iter().zip(writes) {
            version::store::<H>(
                &cell(index.release as usize, lock.head).version,
                lock.old + 2,
            );
        }
        self.acquired = 0;
        Ok(())
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    D: Diagnostics,
    L: Layout<Cell>,
> Drop for Tx<'_, N, R, W, H, M, D, L>
{
    fn drop(&mut self) {
        if self.acquired != 0 {
            self.rollback();
        }
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    D: Diagnostics,
    L: Layout<Cell>,
> Tx<'_, N, R, W, H, M, D, L>
{
    #[inline]
    fn read_cell<const SINGLE: bool>(
        &mut self,
        slot: usize,
        position: Option<usize>,
        last: &mut usize,
    ) -> Result<u32, Fault> {
        *last = usize::MAX;
        let cell = self.layout.get(&self.store.cells, slot)?;
        let hint = if SINGLE || self.next_hint == self.hint_end {
            None
        } else if self.scratch.reads[self.next_hint] == slot {
            let hint = self.scratch.groups[self.next_hint];
            self.next_hint += 1;
            Some(hint)
        } else {
            // A mismatch can append over a hint or move the snapshot
            // past the end of the prefetch pass. Discard the entire tail.
            self.next_hint = self.hint_end;
            None
        };
        if !SINGLE && let Some(write) = self.scratch.pending(slot, self.seen_writes, self.write_len)
        {
            return Ok(write.value);
        }
        let scratch = &mut *self.scratch;
        // Both bit sets are negative filters only. Even a new member of an
        // already observed group consumes one logical read entry.
        let reads = &scratch.reads[..self.read_len];
        let duplicate = if SINGLE || self.seen_slots & bit(slot) == 0 {
            None
        } else if let Some(i) = position
            && reads.get(i).is_some_and(|&read| {
                scratch.counts.scan();
                read == slot
            })
        {
            Some(i)
        } else {
            reads.iter().position(|&read| {
                scratch.counts.scan();
                read == slot
            })
        };
        if self.read_len == R && duplicate.is_none() {
            return Err(Fault::ReadFull);
        }
        let group = hint.map_or_else(|| self.store.head(slot), |hint| hint.head);
        // Most management words are their own heads. Reuse their pin.
        let other = (group != slot)
            .then(|| self.layout.get(&self.store.cells, group))
            .transpose()?;
        let head = other.as_deref().unwrap_or(&cell);
        let prior = if self.seen_groups & bit(group) == 0 {
            None
        } else {
            let groups = &scratch.groups[..self.group_len];
            let mut matches = |entry: &&Observation| {
                scratch.counts.scan();
                entry.head == group
            };
            // A logical index only predicts a group index: siblings compact
            // the directory independently. Never use an unchecked version.
            let entry = if cfg!(feature = "ss-pair-ro") {
                if let Some(i) = duplicate {
                    groups
                        .get(i)
                        .filter(&mut matches)
                        .or_else(|| groups.iter().find(matches))
                } else {
                    // Adjacent words often share the newest group. On a miss,
                    // keep early observations near the front of the search.
                    groups.split_last().and_then(|(last, rest)| {
                        Some(last)
                            .filter(&mut matches)
                            .or_else(|| rest.iter().find(matches))
                    })
                }
            } else {
                groups.iter().find(matches)
            };
            entry.map(|entry| entry.old)
        };
        let old = if let Some(old) = prior {
            // Keep the original version even for a hinted sibling. A later
            // hint may have sampled the same group while it was locked.
            old
        } else if let Some(hint) = hint {
            // Every accepted hinted group spans the end of the prefetch
            // pass, since its version is checked again after the value.
            hint.old
        } else {
            // Extend the common snapshot to this sample. Earlier groups
            // must span it, and this group must still match after the value.
            // Only a writer that published nothing can restore an old word.
            let sample = version::load::<H>(&head.version);
            scratch.validate::<H>(
                &self.layout,
                &self.store.cells,
                self.group_len,
                ConflictReason::Read,
            )?;
            sample
        };
        if old & LOCKED != 0 {
            return Err(scratch.conflict(group, ConflictReason::Read));
        }
        let value = atomic::candidate::<H>(slot, &cell.value);
        if version::load::<H>(&head.version) != old {
            return Err(scratch.conflict(group, ConflictReason::Read));
        }
        if prior.is_none() {
            self.scratch.groups[self.group_len] = Observation { head: group, old };
            self.group_len += 1;
            self.seen_groups |= bit(group);
        }
        *last = duplicate.unwrap_or(self.read_len);
        if duplicate.is_none() {
            self.scratch.reads[self.read_len] = slot;
            self.read_len += 1;
            self.seen_slots |= bit(slot);
        }
        Ok(value)
    }

    #[inline]
    fn write_checked(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if let Some(write) = self.scratch.pending(slot, self.seen_writes, self.write_len) {
            write.value = value;
            return Ok(());
        }
        self.append_write(slot, value)
    }

    #[inline]
    fn append_write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        let write = self
            .scratch
            .writes
            .get_mut(self.write_len)
            .ok_or(Fault::WriteFull)?;
        *write = Write {
            slot,
            value,
            release: 0,
        };
        // Until preparation, both arrays use the same active prefix.
        // Appending after a restore replaces the discarded lock entry too.
        let head = self.store.head(slot);
        // Until planning, old carries the value pin index only for a
        // self-represented slot. Wider logs use the general two-pin path.
        let old = if L::SEGMENTED && W <= u32::MAX as usize && head == slot {
            self.write_len as u64
        } else {
            BLIND
        };
        self.scratch.locks[self.write_len] = Lock { head, old };
        self.seen_writes |= bit(slot);
        self.write_len += 1;
        Ok(())
    }

    // Only a matching active logical read proves the value slot accessible
    // for the lifetime of this guard. A sibling or an unused hint cannot.
    #[cfg(feature = "ss-pair-ro")]
    #[inline]
    fn observed(&mut self, slot: usize, position: usize) -> bool {
        self.scratch.reads[..self.read_len]
            .get(position)
            .is_some_and(|&read| {
                self.scratch.counts.scan();
                read == slot
            })
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    D: Diagnostics,
    L: Layout<Cell>,
> Attempt for Tx<'_, N, R, W, H, M, D, L>
{
    fn prefetch_reads(&mut self, slots: &[usize]) {
        if self.read_len != 0 {
            return;
        }
        self.next_hint = 0;
        self.hint_end = 0;
        for &slot in slots.iter().take(R) {
            if self.layout.get(&self.store.cells, slot).is_ok() {
                let head = self.store.head(slot);
                let Ok(cell) = self.layout.get(&self.store.cells, head) else {
                    continue;
                };
                self.scratch.reads[self.hint_end] = slot;
                self.scratch.groups[self.hint_end] = Observation {
                    head,
                    old: version::load::<H>(&cell.version),
                };
                self.hint_end += 1;
            }
        }
    }

    #[inline]
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.read_cell::<false>(slot, None, &mut 0)
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline]
    fn read_single(&mut self, slot: usize) -> Result<u32, Fault> {
        // Even if the owner read the table generation, a new logical slot
        // can share its group. Keep the directory lookup and validation.
        if self.write_len == 0
            && self.next_hint == self.hint_end
            && (self.read_len == 0
                || (L::SEGMENTED && self.read_len == 1 && self.seen_slots & bit(slot) == 0))
        {
            #[cfg(test)]
            {
                self.used_single = true;
            }
            self.read_cell::<true>(slot, None, &mut 0)
        } else {
            self.read(slot)
        }
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline]
    fn read_prefix_len(&self) -> usize {
        self.read_len
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline]
    fn read_revisit_next(&mut self, slot: usize, cursor: &mut usize) -> Result<u32, Fault> {
        self.read_revisit_at(slot, cursor, &mut 0)
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline]
    fn read_revisit_at(
        &mut self,
        slot: usize,
        cursor: &mut usize,
        last: &mut usize,
    ) -> Result<u32, Fault> {
        let position = *cursor;
        *cursor = position.saturating_add(1);
        self.read_cell::<false>(slot, Some(position), last)
    }

    #[inline]
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.layout.get(&self.store.cells, slot)?;
        self.write_checked(slot, value)
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline]
    fn write_after_single(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if self.write_len == 0
            && (self.read_len == 1 || (L::SEGMENTED && self.read_len == 2))
            && self.observed(slot, self.read_len - 1)
        {
            return self.append_write(slot, value);
        }
        self.write(slot, value)
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline]
    fn write_revisit(&mut self, slot: usize, value: u32, position: usize) -> Result<(), Fault> {
        if self.observed(slot, position) {
            self.write_checked(slot, value)
        } else {
            self.write(slot, value)
        }
    }

    #[cfg(feature = "ss-pair-ro")]
    #[inline(always)]
    fn commit_read_only(self) -> Result<(), Fault> {
        if self.write_len == 0 {
            return Ok(());
        }
        self.commit()
    }

    fn commit(mut self) -> Result<(), Fault> {
        if self.write_len == 0 {
            return Ok(());
        }
        if self.prepare()? && L::SEGMENTED {
            const SMALL: usize = 16;
            return if cfg!(feature = "ss-pair-ro") && W > 1 && self.write_len == 1 {
                self.publish_mapped::<1>()
            } else if W > SMALL && self.write_len <= SMALL {
                self.publish_mapped::<SMALL>()
            } else {
                self.publish_mapped::<W>()
            };
        }
        if L::SEGMENTED {
            self.publish_segmented_fallback()
        } else {
            self.publish_separate()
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
    D: Diagnostics,
    L: Layout<Cell>,
> AttemptAccess for Tx<'_, N, R, W, H, M, D, L>
{
    fn read_slot(&self, index: usize) -> Option<usize> {
        self.scratch.reads[..self.read_len].get(index).copied()
    }
    fn write_slot(&self, index: usize) -> Option<usize> {
        self.scratch.writes[..self.write_len]
            .get(index)
            .map(|write| write.slot)
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    M: VersionGroups,
    D: Diagnostics,
    L: Layout<Cell>,
> AttemptLog for Tx<'_, N, R, W, H, M, D, L>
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
    D: Diagnostics,
    L: Layout<Cell>,
> BranchWrites for Tx<'_, N, R, W, H, M, D, L>
{
    fn save_writes(&self, dst: &mut [u32]) -> Option<usize> {
        let dst = dst.get_mut(..self.write_len)?;
        for (value, write) in dst.iter_mut().zip(&self.scratch.writes) {
            *value = write.value;
        }
        Some(self.write_len)
    }

    fn restore_writes(&mut self, saved: &[u32]) -> bool {
        if saved.len() > self.write_len {
            return false;
        }
        for (write, &value) in self.scratch.writes.iter_mut().zip(saved) {
            write.value = value;
        }
        self.write_len = saved.len();
        true
    }
}

#[cfg(test)]
#[path = "ss_grouped/tests.rs"]
mod tests;
