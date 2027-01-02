use super::*;
use crate::atomic::Step;
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

// Two entries per block for deterministic boundary tests without an allocator.
struct Tiny;
struct Log<T, const I: usize> {
    inline: [T; I],
    blocks: [[T; 2]; 4],
    cap: usize,
}

impl LogFamily for Tiny {
    type Log<T: Copy + Default + Send + 'static, const I: usize> = Log<T, I>;
}

impl<T: Copy + Default + Send + 'static, const I: usize> LogStorage<T> for Log<T, I> {
    fn new() -> Self {
        Self {
            inline: [T::default(); I],
            blocks: [[T::default(); 2]; 4],
            cap: I,
        }
    }
    fn capacity(&self) -> usize {
        self.cap
    }
    fn get(&self, i: usize) -> Option<&T> {
        if i < I {
            return self.inline.get(i);
        }
        (i < self.cap).then(|| &self.blocks[(i - I) / 2][(i - I) % 2])
    }
    fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        if i < I {
            return self.inline.get_mut(i);
        }
        (i < self.cap).then(|| &mut self.blocks[(i - I) / 2][(i - I) % 2])
    }
    fn grow(
        &mut self,
        max_entries: usize,
        max_blocks: usize,
        _: usize,
    ) -> Result<LogGrowth, LogGrowthError> {
        assert_eq!(self.cap, I);
        let blocks = (max_entries - I).div_ceil(2);
        assert!(blocks <= max_blocks && blocks <= self.blocks.len());
        self.cap = max_entries;
        Ok(LogGrowth {
            blocks,
            peak_extra_bytes: 0,
        })
    }
    fn release(&mut self) {
        self.cap = I;
    }
    fn allocated_bytes(&self) -> usize {
        0
    }
}

struct Grouped;
impl VersionGroups for Grouped {
    const FIXED: &'static [(usize, usize)] = &[(1, 3), (5, 3), (7, 6)];
    const NODE_HEADS: &'static [usize] = &[0, 0];
}

type Single = GrowingWithCounters<Tiny>;
type Shared = GrowingWithCounters<Tiny, Grouped>;

fn extended<B: GrowingBackend>() -> B::Scratch<1, 1> {
    let mut cx = B::scratch::<1, 1>();
    for side in [LogSide::Read, LogSide::Write] {
        B::grow_log(&mut cx, side, 8, 4, 0).unwrap();
    }
    assert_eq!(B::log_capacity(&cx), (8, 8));
    cx
}

fn values<const N: usize, M>(db: &Store<N, M>) -> [u32; N] {
    db.cells.each_ref().map(|cell| cell.value.load(SeqCst))
}

fn versions<const N: usize, M>(db: &Store<N, M>) -> [u64; N] {
    db.cells.each_ref().map(|cell| cell.version.load(SeqCst))
}

fn update<const N: usize, M: VersionGroups>(db: &Store<N, M>, slot: usize) {
    let mut cx = Growing::<Tiny, M>::scratch::<0, 1>();
    let mut tx = Growing::<Tiny, M>::begin(db, &mut cx).unwrap();
    tx.write(slot, 99).unwrap();
    tx.commit().unwrap();
}

#[test]
fn empty_logs_growth_exact_limits_abort_and_reuse() {
    let db = Single::init([0; 9]);
    let mut cx = Single::scratch::<0, 0>();
    for side in [LogSide::Read, LogSide::Write] {
        let mut tx = Single::begin(&db, &mut cx).unwrap();
        tx.prefetch_reads(&[0, usize::MAX]);
        assert_eq!(tx.read(usize::MAX), Err(Fault::OutOfBounds));
        assert_eq!(tx.write(9, 1), Err(Fault::OutOfBounds));
        if side == LogSide::Read {
            assert_eq!(tx.read_single(0), Err(Fault::ReadFull));
        } else {
            assert_eq!(tx.read_single(0), Ok(0));
            assert_eq!(tx.write_after_single(0, 1), Err(Fault::WriteFull));
        }
        tx.abort();
        Single::grow_log(&mut cx, side, 7, 4, 0).unwrap();
    }
    assert_eq!(Single::log_capacity(&cx), (7, 7));
    Single::start_log_run(&mut cx, (usize::MAX, usize::MAX));
    let mut tx = Single::begin(&db, &mut cx).unwrap();
    for i in 0..7 {
        assert_eq!(tx.read(i), Ok(0));
    }
    assert_eq!(tx.read(5), Ok(0));
    assert_eq!(tx.read(7), Err(Fault::ReadFull));
    tx.abort();
    let mut tx = Single::begin(&db, &mut cx).unwrap();
    for i in (0..7).rev() {
        tx.write(i, 42).unwrap();
    }
    tx.write_revisit(0, 7, usize::MAX).unwrap();
    assert_eq!(tx.read(0), Ok(7));
    assert_eq!(tx.write(8, 1), Err(Fault::WriteFull));
    tx.abort();
    assert_eq!(
        Single::log_usage(&cx),
        LogUsage {
            reads: 7,
            groups: 7,
            writes: 7,
            locks: 0
        }
    );
    assert_eq!(values(&db), [0; 9]);
    Single::start_log_run(&mut cx, (1, 2));
    let mut tx = Single::begin(&db, &mut cx).unwrap();
    assert_eq!(tx.read(3), Ok(0));
    tx.write(3, 1).unwrap();
    tx.write(4, 2).unwrap();
    assert_eq!(tx.read(4), Ok(2));
    assert_eq!(tx.read(5), Err(Fault::ReadFull));
    tx.abort();
    let mut tx = Single::begin(&db, &mut cx).unwrap();
    tx.write(3, 1).unwrap();
    tx.write(4, 2).unwrap();
    assert_eq!(tx.write(5, 3), Err(Fault::WriteFull));
    tx.abort();
    assert_eq!(
        Single::log_usage(&cx),
        LogUsage {
            reads: 1,
            groups: 1,
            writes: 2,
            locks: 0
        }
    );
    Single::release_logs(&mut cx);
    assert_eq!(Single::log_capacity(&cx), (0, 0));
    let mut tx = Single::begin(&db, &mut cx).unwrap();
    assert_eq!(tx.read(0), Err(Fault::ReadFull));
    tx.abort();
    assert_eq!(Single::into_values(db), [0; 9]);
}

#[test]
fn grouped_restore_preserves_reads_and_replaces_discarded_lock_candidates() {
    let db = Shared::init([0, 1, 2, 3, 4, 5, 6, 7]);
    let mut cx = extended::<Shared>();
    let mut tx = Shared::begin(&db, &mut cx).unwrap();
    for slot in [1, 0, 4, 5, 3] {
        assert_eq!(tx.read(slot), Ok(slot as u32));
    }
    for slot in [1, 0, 4, 5] {
        tx.write(slot, 10 + slot as u32).unwrap();
    }
    let mut saved = [0; 4];
    assert_eq!(tx.save_writes(&mut saved), Some(4));
    tx.write(5, 55).unwrap();
    tx.write(2, 22).unwrap();
    tx.write(3, 33).unwrap();
    assert_eq!(tx.read(6), Ok(6));
    assert_eq!(tx.save_writes(&mut saved), None);
    assert_eq!(saved, [11, 10, 14, 15]);
    assert!(!tx.restore_writes(&[1; 7]));
    assert!(tx.restore_writes(&saved));
    assert_eq!(tx.read(5), Ok(15));
    assert_eq!(tx.read(3), Ok(3));
    tx.write(7, 17).unwrap();
    let log = tx.access().unwrap();
    assert_eq!(log.read_slot(5), Some(6));
    assert_eq!(log.read_slot(6), None);
    assert_eq!(log.write_slot(4), Some(7));
    assert_eq!(log.write_slot(5), None);
    assert_eq!(log.write_slot(usize::MAX), None);
    tx.commit().unwrap();
    assert_eq!(
        Shared::log_usage(&cx),
        LogUsage {
            reads: 6,
            groups: 4,
            writes: 6,
            locks: 4
        }
    );
    assert_eq!(
        Shared::take_counters(&mut cx).unwrap().cas_attempts,
        Some(4)
    );
    assert_eq!(versions(&db), [2, 0, 0, 2, 2, 0, 2, 0]);
    assert_eq!(Shared::into_values(db), [10, 11, 2, 3, 14, 15, 6, 17]);
}

#[test]
fn later_sibling_read_binds_earlier_blind_write_and_protects_aborted_observations() {
    let mut cx = extended::<Shared>();
    for second in [3, 5, 6] {
        let db = Shared::init([0; 8]);
        let mut tx = Shared::begin(&db, &mut cx).unwrap();
        tx.write(1, 44).unwrap();
        for slot in [0, 2, 4, 3] {
            assert_eq!(tx.read(slot), Ok(0));
        }
        update(&db, 5);
        assert_eq!(tx.read(second), Err(Fault::Conflict(ConflictReason::Read)));
        tx.abort();
        assert_eq!(Shared::last_conflict_slot(&cx), Some(3));
        assert_eq!(values(&db), [0, 0, 0, 0, 0, 99, 0, 0]);
    }
    let db = Shared::init([0; 8]);
    let mut tx = Shared::begin(&db, &mut cx).unwrap();
    tx.write(1, 44).unwrap();
    assert_eq!(tx.read(5), Ok(0));
    update(&db, 3);
    assert_eq!(tx.commit(), Err(Fault::Conflict(ConflictReason::WriteLock)));
    assert_eq!(versions(&db), [0, 0, 0, 2, 0, 0, 0, 0]);
    Shared::start_log_run(&mut cx, (1, 1));
    let mut tx = Shared::begin(&db, &mut cx).unwrap();
    assert_eq!(tx.read(1), Ok(0));
    assert_eq!(tx.read(5), Err(Fault::ReadFull));
    tx.abort();
    let mut tx = Shared::begin(&db, &mut cx).unwrap();
    tx.write(1, 8).unwrap();
    assert_eq!(tx.write(5, 7), Err(Fault::WriteFull));
    tx.abort();
    assert_eq!(Shared::into_values(db), [0, 0, 0, 99, 0, 0, 0, 0]);
}

#[test]
fn stale_observation_or_version_limit_rolls_back_sorted_prefix_before_reuse() {
    for failure in [
        Fault::Conflict(ConflictReason::WriteLock),
        Fault::VersionExhausted,
        Fault::Conflict(ConflictReason::Validation),
    ] {
        let mut db = Single::init([0; 8]);
        let mut cx = extended::<Single>();
        if failure == Fault::VersionExhausted {
            db.cells[5].version.store(u64::MAX - 1, SeqCst);
        }
        update(&db, 1);
        let mut tx = Single::begin(&db, &mut cx).unwrap();
        for i in [0, 3, 1, 2, 5, 7] {
            tx.read(i).unwrap();
        }
        for slot in [6, 0, 5, 1, 4, 3, 2] {
            tx.write(slot, 42).unwrap();
        }
        if failure == Fault::Conflict(ConflictReason::WriteLock) {
            update(&db, 5);
        } else if failure == Fault::Conflict(ConflictReason::Validation) {
            update(&db, 7);
        }
        let old = values(&db);
        let words = versions(&db);
        assert_eq!(tx.commit(), Err(failure));
        assert_eq!(values(&db), old);
        assert_eq!(versions(&db), words);
        let expected = if failure == Fault::Conflict(ConflictReason::Validation) {
            7
        } else {
            6
        };
        assert_eq!(
            Single::take_counters(&mut cx).unwrap().cas_attempts,
            Some(expected)
        );
        if failure == Fault::VersionExhausted {
            db.cells[0].version.store(1, SeqCst);
            assert_eq!(Single::rebase(&mut db), Err(RebaseError::Locked));
            assert_eq!(db.cells[5].version.load(SeqCst), u64::MAX - 1);
            db.cells[0].version.store(0, SeqCst);
            Single::rebase(&mut db).unwrap();
            assert_eq!(values(&db), old);
        }
        let mut tx = Single::begin(&db, &mut cx).unwrap();
        for (slot, value) in old.into_iter().enumerate() {
            assert_eq!(tx.read(slot), Ok(value));
            tx.write(slot, 22).unwrap();
        }
        tx.commit().unwrap();
        assert_eq!(Single::last_conflict_slot(&cx), None);
        assert_eq!(Single::into_values(db), [22; 8]);
    }
}

struct Guard<'a> {
    cells: &'a [Cell; 4],
    supported: bool,
}

impl SegmentGuard<Cell> for Guard<'_> {
    type Cell<'a>
        = &'a Cell
    where
        Self: 'a;
    fn cell(&self, offset: usize) -> Option<&Cell> {
        self.cells.get(offset)
    }

    fn with_segments<T>(&self, f: impl FnOnce(&[&[Cell]], usize) -> T) -> Option<T> {
        if !self.supported {
            return None;
        }
        Some(f(&[&self.cells[..2], &self.cells[2..]], 2))
    }
}

#[test]
fn segmented_writes_pin_non_destination_heads_and_publish_all_values_before_release() {
    static STORES: AtomicUsize = AtomicUsize::new(0);
    struct Order;
    impl Observer for Order {
        fn step(step: Step) {
            match step {
                Step::Store(_) => {
                    STORES.fetch_add(1, SeqCst);
                }
                Step::Store64(2) => assert_eq!(STORES.load(SeqCst), 4),
                _ => {}
            }
        }
    }
    type B = Engine<Order, Grouped, Tiny, Counts<(), 1>>;
    let db = B::init([0, 1]);
    let cells = [2, 3, 4, 5].map(B::init_cell);
    let mut cx = extended::<B>();
    for supported in [false, true] {
        let mut tx = B::begin_with_segments(
            &db,
            &mut cx,
            Guard {
                cells: &cells,
                supported,
            },
        )
        .unwrap();
        for slot in [0, 2, 4] {
            assert_eq!(tx.read(slot), Ok(slot as u32));
        }
        for slot in [5, 0, 3, 2] {
            tx.write(slot, slot as u32 + 10).unwrap();
        }
        let result = tx.commit();
        if !supported {
            assert_eq!(result, Err(Fault::OutOfBounds));
            assert_eq!(B::take_counters(&mut cx).unwrap().cas_attempts, Some(0));
            assert_eq!(values(&db), [0, 1]);
            assert_eq!(cells.each_ref().map(|c| c.value.load(SeqCst)), [2, 3, 4, 5]);
        } else {
            result.unwrap();
        }
    }
    assert_eq!(B::take_counters(&mut cx).unwrap().cas_attempts, Some(3));
    assert_eq!(versions(&db), [2, 0]);
    assert_eq!(values(&db), [10, 1]);
    assert_eq!(
        cells.each_ref().map(|c| c.version.load(SeqCst)),
        [2, 0, 2, 0]
    );
    assert_eq!(cells.map(B::into_value), [12, 13, 4, 15]);
}

#[test]
fn grouped_late_exhaustion_and_locked_head_restore_only_acquired_versions() {
    for (word, expected) in [
        (1, Fault::Conflict(ConflictReason::WriteLock)),
        (u64::MAX - 1, Fault::VersionExhausted),
    ] {
        let db = Shared::init([0; 8]);
        let mut cx = extended::<Shared>();
        db.cells[6].version.store(word, SeqCst);
        let mut tx = Shared::begin(&db, &mut cx).unwrap();
        for slot in [7, 1, 0, 4, 2, 5, 3] {
            tx.write(slot, 42).unwrap();
        }
        assert_eq!(tx.commit(), Err(expected));
        assert_eq!(values(&db), [0; 8]);
        assert_eq!(versions(&db), [0, 0, 0, 0, 0, 0, word, 0]);
        db.cells[6].version.store(0, SeqCst);
        let mut tx = Shared::begin(&db, &mut cx).unwrap();
        tx.write(7, 43).unwrap();
        tx.commit().unwrap();
        assert_eq!(Shared::into_values(db), [0, 0, 0, 0, 0, 0, 0, 43]);
    }
}
