//! Fixed TL2 with the exact same physical heads as grouped SS-STM.
//! The clock and snapshot rules are unchanged. Keep logical addresses in
//! both logs and acquire each physical head once, including partial writes.
use super::{
    tl2::{self, Access},
    version::{self, AtomicVersion},
    version_groups,
};
use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{AccessCounts as Counts, Diagnostics},
};
use core::marker::PhantomData;
use stm_spi::{
    Attempt, Backend, ConflictReason, Counters, Fault, Log, Rebase, RebaseError, VersionGroups,
};

/// Fixed TL2 with one active 64-bit versioned lock per group in `M`.
pub type GroupedTl2<M> = Engine<Native, M, ()>;
/// Diagnostic variant. Counts physical lock and clock CAS attempts.
pub type GroupedTl2WithCounters<M> = Engine<Native, M, Counts>;

pub struct Engine<H, M, D>(PhantomData<(H, M, D)>);

pub struct Store<const N: usize, M> {
    clock: AtomicVersion,
    fixed: version_groups::Store<N, M>,
}

#[cfg(feature = "test-hooks")]
impl<const N: usize, M: VersionGroups> Store<N, M> {
    pub fn version_head(&self, slot: usize) -> Option<usize> {
        self.fixed.version_head(slot)
    }
}

#[derive(Default, Clone, Copy)]
struct Lock {
    head: usize,
    old: u64,
}

pub struct Scratch<const R: usize, const W: usize, D> {
    counts: D,
    log: Log<R, W, u64>,
    locks: [Lock; W],
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D>
{
    store: &'a Store<N, M>,
    scratch: &'a mut Scratch<R, W, D>,
    rv: u64,
    acquired: usize,
    access: Access,
    hook: PhantomData<H>,
}

impl<H: Observer, M: VersionGroups, D: Diagnostics> Backend for Engine<H, M, D> {
    const ID: &'static str = backend_id!("tl2-grouped", u64, D::ENABLED);
    const READ_ONLY_HINT: bool = false;
    const SINGLE_WORD_HINT: bool = false;
    type Store<const N: usize> = Store<N, M>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, M, D>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N, M> {
        Store {
            clock: AtomicVersion::new(0),
            fixed: version_groups::Store::new(initial),
        }
    }

    fn into_values<const N: usize>(store: Store<N, M>) -> [u32; N] {
        store.fixed.cells.map(|cell| cell.value.into_inner())
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W, D> {
        Scratch {
            counts: D::default(),
            log: Log::new(),
            locks: [Lock::default(); W],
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
        store: &'a Store<N, M>,
        scratch: &'a mut Scratch<R, W, D>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        scratch.counts.count(|d| &mut d.attempts);
        scratch.log.reset();
        Ok(Tx {
            store,
            scratch,
            rv: version::load::<H>(&store.clock),
            acquired: 0,
            access: Access::Ordinary,
            hook: PhantomData,
        })
    }
}

impl<H: Observer, M: VersionGroups, D: Diagnostics> Rebase for Engine<H, M, D> {
    fn rebase<const N: usize>(store: &mut Store<N, M>) -> Result<(), RebaseError> {
        if store
            .fixed
            .cells
            .iter()
            .any(|c| version::load::<Native>(&c.version) & 1 != 0)
        {
            return Err(RebaseError::Locked);
        }
        version::reset(&store.clock, 0);
        for cell in &store.fixed.cells {
            version::reset(&cell.version, 0);
        }
        Ok(())
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, M: VersionGroups, D: Diagnostics> crate::model::FixedFixture for Engine<H, M, D> {
    type Instrumented<T: Observer> = Engine<T, M, D>;
    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N, M> {
        let store = Self::init(initial);
        version::reset(&store.clock, tl2::MAX_VERSION - 2);
        store
    }
}

impl_log_access!(Tx<'_, N, R, W, H, M, D>, H: Observer, M: VersionGroups, D: Diagnostics);

impl<const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D> Drop
    for Tx<'_, N, R, W, H, M, D>
{
    fn drop(&mut self) {
        for lock in &self.scratch.locks[..self.acquired] {
            version::store::<H>(&self.store.fixed.cells[lock.head].version, lock.old);
        }
        self.scratch.log.reset();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D: Diagnostics>
    Tx<'_, N, R, W, H, M, D>
{
    #[inline]
    fn read_cell<const SINGLE: bool>(&mut self, slot: usize) -> Result<u32, Fault> {
        let fixed = &self.store.fixed;
        let cell = fixed.cells.get(slot).ok_or(Fault::OutOfBounds)?;
        let Scratch { log, counts, .. } = &mut *self.scratch;
        self.access
            .read::<SINGLE, N, _, _, _>(log, counts, slot, || {
                tl2::sample::<H>(
                    slot,
                    &cell.value,
                    &fixed.cells[fixed.head(slot)].version,
                    self.rv,
                )
            })
    }

    #[inline]
    fn write_cell<const SINGLE: bool>(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        let Scratch { log, counts, .. } = &mut *self.scratch;
        self.access
            .write::<SINGLE, _, _, _>(log, counts, slot, value)
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, M: VersionGroups, D: Diagnostics>
    Attempt for Tx<'_, N, R, W, H, M, D>
{
    #[inline]
    fn begin_read_only(&mut self, elide_log: bool) {
        self.access
            .select(&self.scratch.log, &mut self.scratch.counts, elide_log);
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

    fn commit(mut self) -> Result<(), Fault> {
        let fixed = &self.store.fixed;
        let Scratch { log, counts, locks } = &mut *self.scratch;
        let writes = log.writes();
        if writes.is_empty() {
            return Ok(());
        }
        let locks = &mut locks[..writes.len()];
        for (lock, entry) in locks.iter_mut().zip(writes) {
            lock.head = fixed.head(entry.slot);
        }
        locks.sort_unstable_by_key(|lock| lock.head);
        // Compact in place. Drop only restores the acquired prefix, even
        // when we fail before all distinct heads have been enumerated.
        for i in 0..locks.len() {
            let head = locks[i].head;
            if self.acquired != 0 && locks[self.acquired - 1].head == head {
                continue;
            }
            let old = tl2::acquire::<H>(&fixed.cells[head].version, counts)?;
            locks[self.acquired] = Lock { head, old };
            self.acquired += 1;
        }
        let locks = &locks[..self.acquired];
        let limit = tl2::MAX_VERSION;
        #[cfg(any(test, feature = "test-hooks"))]
        let limit = version::limit::<H>(limit);
        let wv = tl2::reserve::<H>(&self.store.clock, limit, counts)? << 1;
        counts.validation();
        if !self.access.validate_pair(log, counts, |(), counts| {
            // The saved version is in the separate physical lock plan.
            counts.scan();
            locks[0].old
        })? {
            for read in log.reads() {
                counts.scan();
                counts.count(|d| &mut d.rechecked_versions);
                let head = fixed.head(read.slot);
                let word = version::load::<H>(&fixed.cells[head].version);
                let valid = if word & 1 == 0 {
                    word == read.metadata
                } else {
                    locks
                        .binary_search_by_key(&head, |lock| {
                            counts.scan();
                            lock.head
                        })
                        .is_ok_and(|i| locks[i].old == read.metadata)
                };
                if !valid {
                    return Err(Fault::Conflict(ConflictReason::Validation));
                }
            }
        }
        // Every logical slot was checked at write time, and every head
        // was resolved and locked above. No map lookup during publication.
        for entry in writes {
            atomic::store::<H>(&fixed.cells[entry.slot].value, entry.value);
        }
        for lock in locks {
            version::store::<H>(&fixed.cells[lock.head].version, wv);
        }
        self.acquired = 0;
        Ok(())
    }

    fn abort(self) {
        drop(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::Ordering::SeqCst;
    use stm_spi::{AttemptLog, ConflictReason::*};

    struct Map;
    impl VersionGroups for Map {
        const FIXED: &'static [(usize, usize)] = &[(0, 2), (1, 2)];
    }
    type B = GroupedTl2WithCounters<Map>;

    #[test]
    fn sibling_change_invalidates_self_lock_even_when_the_value_did_not_change() {
        let store = B::init([11, 12, 13, 14]);
        let mut a = B::scratch::<1, 2>();
        let mut b = B::scratch::<0, 1>();
        let mut reader = B::begin(&store, &mut a).unwrap();
        assert_eq!(reader.read(0), Ok(11));
        assert_eq!(reader.read(1), Err(Fault::ReadFull));
        reader.abort();
        let mut reader = B::begin(&store, &mut a).unwrap();
        assert_eq!(reader.read(0), Ok(11));
        reader.write(1, 100).unwrap();
        reader.write(3, 101).unwrap();
        assert_eq!(reader.write(0, 102), Err(Fault::WriteFull));
        reader.abort();
        let mut reader = B::begin(&store, &mut a).unwrap();
        assert_eq!(reader.read(0), Ok(11));
        reader.write(1, 100).unwrap();
        reader.write(3, 101).unwrap();
        let mut writer = B::begin(&store, &mut b).unwrap();
        writer.write(2, 13).unwrap();
        writer.commit().unwrap();
        assert_eq!(reader.commit(), Err(Fault::Conflict(Validation)));
        assert_eq!(store.clock.load(SeqCst), 2);
        assert_eq!(
            store.fixed.cells.each_ref().map(|c| c.version.load(SeqCst)),
            [0, 0, 2, 0]
        );
        let mut next = B::begin(&store, &mut a).unwrap();
        assert_eq!(next.read(1), Ok(12));
        next.write(1, 3).unwrap();
        next.write(0, 4).unwrap();
        assert_eq!(next.write_count(), 2);
        assert_eq!(next.read(0), Ok(4));
        assert_eq!(next.read(1), Ok(3));
        next.commit().unwrap();
        assert_eq!(store.fixed.cells[2].version.load(SeqCst), 6);
        assert_eq!(B::into_values(store), [4, 3, 13, 14]);
    }

    #[test]
    fn failed_lock_and_exhaustion_restore_each_head_once_and_allow_reuse() {
        let mut store = B::init([1, 2, 3, 4]);
        let mut scratch = B::scratch::<1, 3>();
        store.fixed.cells[3].version.store(1, SeqCst);
        let change = |store: &Store<4, Map>, scratch: &mut _| {
            let mut tx = B::begin(store, scratch).unwrap();
            for i in [3, 1, 0] {
                tx.write(i, 9).unwrap();
            }
            tx.commit()
        };
        assert_eq!(
            change(&store, &mut scratch),
            Err(Fault::Conflict(WriteLock))
        );
        assert_eq!(store.fixed.cells[2].version.load(SeqCst), 0);
        assert_eq!(B::rebase(&mut store), Err(RebaseError::Locked));
        store.fixed.cells[3].version.store(0, SeqCst);
        store.clock.store(tl2::MAX_VERSION, SeqCst);
        assert_eq!(change(&store, &mut scratch), Err(Fault::VersionExhausted));
        let mut tx = B::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(1), Ok(2));
        tx.commit().unwrap();
        B::rebase(&mut store).unwrap();
        change(&store, &mut scratch).unwrap();
        assert_eq!(B::into_values(store), [9, 9, 3, 9]);
    }
}
