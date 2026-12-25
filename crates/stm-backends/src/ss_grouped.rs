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
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{
    Attempt, AttemptAccess, AttemptLog, AttemptOutcome, Backend, BranchWrites, ConflictReason,
    Counters, Fault, Rebase, RebaseError, VersionGroups,
};

const LOCKED: u64 = 1;
const UNASSIGNED: u32 = u32::MAX;

/// Fixed-store SS-STM using one 64-bit versioned lock per group in `M`.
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
struct Cell {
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
        // indices cannot fit, the whole store keeps the identity mapping.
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
> {
    store: &'a Store<N, M>,
    scratch: &'a mut Scratch<R, W, D>,
    observer: PhantomData<H>,
    read_len: usize,
    group_len: usize,
    write_len: usize,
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
            cells: initial.map(|value| Cell {
                value: AtomicU32::new(value),
                version: AtomicVersion::new(0),
                head: UNASSIGNED,
            }),
            _identity: 0,
            map: PhantomData,
        };
        store.assign_heads();
        store
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        store.cells.map(|cell| cell.value.into_inner())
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
        scratch.conflict = usize::MAX;
        Ok(Tx {
            store,
            scratch,
            observer: PhantomData,
            read_len: 0,
            group_len: 0,
            write_len: 0,
            seen_slots: 0,
            seen_groups: 0,
            seen_writes: 0,
            next_hint: 0,
            hint_end: 0,
            acquired: 0,
        })
    }
}

impl<H: Observer, M: VersionGroups, D: Diagnostics> Rebase for Engine<H, M, D> {
    fn rebase<const N: usize>(store: &mut Self::Store<N>) -> Result<(), RebaseError> {
        // Include unused words. Any physical slot can be a head, and no
        // metadata may change on an unsuccessful exclusive reset.
        for cell in &store.cells {
            if version::load::<Native>(&cell.version) & LOCKED != 0 {
                return Err(RebaseError::Locked);
            }
        }
        for cell in &store.cells {
            version::reset(&cell.version, 0);
        }
        Ok(())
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

#[inline]
fn bit(slot: usize) -> u64 {
    1u64.wrapping_shl(slot as u32)
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D: Diagnostics>
    Tx<'_, N, R, W, H, M, D>
{
    fn conflict(&mut self, head: usize, reason: ConflictReason) -> Fault {
        self.scratch.conflict = head;
        Fault::Conflict(reason)
    }

    fn validate(&mut self, reason: ConflictReason) -> Result<(), Fault> {
        self.scratch.counts.validation();
        for entry in &self.scratch.groups[..self.group_len] {
            self.scratch.counts.scan();
            if entry.old != COVERED
                && version::load::<H>(&self.store.cells[entry.head].version) != entry.old
            {
                return Err(self.conflict(entry.head, reason));
            }
        }
        Ok(())
    }

    // A clear bit proves absence. Collisions and writes discarded by a
    // branch restore may leave extra bits, so check the active prefix.
    #[inline]
    fn pending(&mut self, slot: usize) -> Option<&mut Write> {
        if self.seen_writes & bit(slot) == 0 {
            return None;
        }
        self.scratch.writes[..self.write_len]
            .iter_mut()
            .find(|write| {
                self.scratch.counts.scan();
                write.slot == slot
            })
    }

    // Finish every log search before the first CAS. Link by group at
    // commit, since a read of a sibling may follow a buffered blind write.
    fn plan_writes(&mut self) -> usize {
        let scratch = &mut *self.scratch;
        let locks = &mut scratch.locks[..self.write_len];
        locks.sort_unstable_by_key(|lock| lock.head);
        let mut len = 0usize;
        for index in 0..locks.len() {
            let mut lock = locks[index];
            if len != 0 && locks[len - 1].head == lock.head {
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
        len
    }

    fn acquire(&mut self, index: usize) -> Result<(), Fault> {
        let Lock { head, mut old } = self.scratch.locks[index];
        let word = &self.store.cells[head].version;
        if old == BLIND {
            old = version::load::<H>(word);
            if old & LOCKED != 0 {
                return Err(self.conflict(head, ConflictReason::WriteLock));
            }
            self.scratch.locks[index].old = old;
        }
        self.scratch.counts.cas();
        if version::cas::<H>(word, old, old | LOCKED).is_err() {
            return Err(self.conflict(head, ConflictReason::WriteLock));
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

    fn release(&mut self, increment: u64) {
        for lock in &self.scratch.locks[..self.acquired] {
            version::store::<H>(&self.store.cells[lock.head].version, lock.old + increment);
        }
        self.acquired = 0;
    }

    fn prepare(&mut self) -> Result<(), Fault> {
        for index in 0..self.plan_writes() {
            self.acquire(index)?;
        }
        // All covered observations were checked by the successful CASes.
        // Other observations must span this instant with all locks held.
        self.validate(ConflictReason::Validation)
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D: Diagnostics>
    Drop for Tx<'_, N, R, W, H, M, D>
{
    fn drop(&mut self) {
        if self.acquired != 0 {
            self.release(0);
        }
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D: Diagnostics>
    Attempt for Tx<'_, N, R, W, H, M, D>
{
    fn prefetch_reads(&mut self, slots: &[usize]) {
        if self.read_len != 0 {
            return;
        }
        self.next_hint = 0;
        self.hint_end = 0;
        for &slot in slots.iter().take(R) {
            if slot < N {
                let head = self.store.head(slot);
                self.scratch.reads[self.hint_end] = slot;
                self.scratch.groups[self.hint_end] = Observation {
                    head,
                    old: version::load::<H>(&self.store.cells[head].version),
                };
                self.hint_end += 1;
            }
        }
    }

    #[inline]
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        let hint = if self.next_hint == self.hint_end {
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
        if let Some(write) = self.pending(slot) {
            return Ok(write.value);
        }
        let scratch = &mut *self.scratch;
        // Both bit sets are negative filters only. Even a new member of an
        // already observed group consumes one logical read entry.
        let duplicate = self.seen_slots & bit(slot) != 0
            && scratch.reads[..self.read_len].iter().any(|&read| {
                scratch.counts.scan();
                read == slot
            });
        if self.read_len == R && !duplicate {
            return Err(Fault::ReadFull);
        }
        let group = hint.map_or_else(|| self.store.head(slot), |hint| hint.head);
        let prior = if self.seen_groups & bit(group) == 0 {
            None
        } else {
            scratch.groups[..self.group_len]
                .iter()
                .find(|entry| {
                    scratch.counts.scan();
                    entry.head == group
                })
                .map(|entry| entry.old)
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
            let sample = version::load::<H>(&self.store.cells[group].version);
            self.validate(ConflictReason::Read)?;
            sample
        };
        if old & LOCKED != 0 {
            return Err(self.conflict(group, ConflictReason::Read));
        }
        let value = atomic::candidate::<H>(slot, &self.store.cells[slot].value);
        if version::load::<H>(&self.store.cells[group].version) != old {
            return Err(self.conflict(group, ConflictReason::Read));
        }
        if prior.is_none() {
            self.scratch.groups[self.group_len] = Observation { head: group, old };
            self.group_len += 1;
            self.seen_groups |= bit(group);
        }
        if !duplicate {
            self.scratch.reads[self.read_len] = slot;
            self.read_len += 1;
            self.seen_slots |= bit(slot);
        }
        Ok(value)
    }

    #[inline]
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        if let Some(write) = self.pending(slot) {
            write.value = value;
            return Ok(());
        }
        let write = self
            .scratch
            .writes
            .get_mut(self.write_len)
            .ok_or(Fault::WriteFull)?;
        *write = Write { slot, value };
        // Until preparation, both arrays use the same active prefix.
        // Appending after a restore replaces the discarded lock entry too.
        self.scratch.locks[self.write_len] = Lock {
            head: self.store.head(slot),
            old: BLIND,
        };
        self.seen_writes |= bit(slot);
        self.write_len += 1;
        Ok(())
    }

    fn commit(mut self) -> Result<(), Fault> {
        if self.write_len == 0 {
            return Ok(());
        }
        if let Err(fault) = self.prepare() {
            self.release(0);
            return Err(fault);
        }
        // Slots and version increments were checked before the first store.
        for write in &self.scratch.writes[..self.write_len] {
            atomic::store::<H>(&self.store.cells[write.slot].value, write.value);
        }
        self.release(2);
        Ok(())
    }

    fn abort(self) {}
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D: Diagnostics>
    AttemptAccess for Tx<'_, N, R, W, H, M, D>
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

impl<const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D: Diagnostics>
    AttemptLog for Tx<'_, N, R, W, H, M, D>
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

impl<const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D: Diagnostics>
    BranchWrites for Tx<'_, N, R, W, H, M, D>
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
