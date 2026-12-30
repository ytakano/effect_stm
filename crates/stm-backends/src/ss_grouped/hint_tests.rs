use super::*;

const OPTIMIZED: bool = cfg!(feature = "ss-pair-ro");

#[test]
fn logical_positions_and_group_positions_are_checked_independently() {
    let db = B::init([10, 11, 12, 13, 14]);
    let mut cx = B::scratch::<5, 2>();
    let mut tx = B::begin(&db, &mut cx).unwrap();
    for slot in [0, 1, 3] {
        assert_eq!(tx.read(slot), Ok(10 + slot as u32));
    }
    assert_eq!(tx.read_prefix_len(), if OPTIMIZED { 3 } else { 0 });
    let mut cursor = 2;
    let mut last = 0;
    tx.scratch.counts.take().unwrap();
    assert_eq!(tx.read_revisit_at(3, &mut cursor, &mut last), Ok(13));
    let scans = tx.scratch.counts.take().unwrap().scanned_entries;
    assert_eq!(scans, Some(if OPTIMIZED { 2 } else { 6 }));
    assert_eq!(
        (cursor, last),
        if OPTIMIZED { (3, 2) } else { (2, usize::MAX) }
    );
    // A new logical sibling needs just the most recent group observation.
    assert_eq!(tx.read(4), Ok(14));
    let scans = tx.scratch.counts.take().unwrap().scanned_entries;
    assert_eq!(scans, Some(if OPTIMIZED { 1 } else { 3 }));
    tx.commit_read_only().unwrap();

    let mut tx = B::begin(&db, &mut cx).unwrap();
    for slot in [1, 0, 3] {
        tx.read(slot).unwrap();
    }
    tx.scratch.counts.take().unwrap();
    assert_eq!(tx.read(2), Ok(12));
    let scans = tx.scratch.counts.take().unwrap().scanned_entries;
    assert_eq!(scans, Some(if OPTIMIZED { 2 } else { 1 }));
    tx.commit_read_only().unwrap();

    // Logical position 1 is a sibling, group position 1 belongs to slot 3.
    // Different versions make an unchecked group prediction observable.
    update(&db, &[(3, 33)]).unwrap();
    let mut tx = B::begin(&db, &mut cx).unwrap();
    tx.prefetch_reads(&[1, 2, 3, 4]);
    assert_eq!(tx.read_single(1), Ok(11));
    assert!(!tx.used_single);
    assert_eq!(tx.read(2), Ok(12));
    assert_eq!(tx.read(3), Ok(33));
    cursor = 1;
    assert_eq!(tx.read_revisit_at(2, &mut cursor, &mut last), Ok(12));
    assert_eq!(last, if OPTIMIZED { 1 } else { usize::MAX });
    cursor = 0;
    assert_eq!(tx.read_revisit_at(3, &mut cursor, &mut last), Ok(33));
    assert_eq!(last, if OPTIMIZED { 2 } else { usize::MAX });
    cursor = usize::MAX;
    assert_eq!(tx.read_revisit_next(2, &mut cursor), Ok(12));
    assert_eq!(cursor, usize::MAX);
    assert_eq!((tx.read_count(), tx.group_len), (3, 2));
    update(&db, &[(1, 71)]).unwrap();
    cursor = 1;
    last = 1;
    assert_eq!(tx.read_revisit_at(2, &mut cursor, &mut last), Err(READ));
    assert_eq!(last, usize::MAX);
    tx.abort();
    assert_eq!(B::last_conflict_slot(&cx), Some(1));
    assert_eq!(B::into_values(db), [10, 71, 12, 33, 14]);
}

#[test]
fn wrong_hints_keep_logical_capacity_and_pending_writes_across_restores() {
    let db = B::init([0, 1, 2, 3, 4]);
    let mut cx = B::scratch::<1, 1>();
    for (slot, error) in [(2, Fault::ReadFull), (5, Fault::OutOfBounds)] {
        let mut tx = B::begin(&db, &mut cx).unwrap();
        assert_eq!(tx.read_single(1), Ok(1));
        assert_eq!(tx.used_single, OPTIMIZED);
        let (mut cursor, mut last) = (0, 0);
        assert_eq!(tx.read_revisit_at(slot, &mut cursor, &mut last), Err(error));
        assert_eq!((last, tx.read_count()), (usize::MAX, 1));
        tx.abort();
    }
    for (slot, error) in [(1, Fault::WriteFull), (5, Fault::OutOfBounds)] {
        let mut tx = B::begin(&db, &mut cx).unwrap();
        assert_eq!(tx.read_single(1), Ok(1));
        tx.write_after_single(2, 10).unwrap();
        tx.write_revisit(2, 11, 0).unwrap();
        assert_eq!(tx.write_slot(0), Some(2));
        let (mut cursor, mut last) = (0, 0);
        assert_eq!(tx.read_revisit_at(2, &mut cursor, &mut last), Ok(11));
        assert_eq!(last, usize::MAX);
        assert_eq!(tx.write_revisit(slot, 88, 0), Err(error));
        tx.abort();
    }
    let mut tx = B::begin(&db, &mut cx).unwrap();
    assert_eq!(tx.read_single(2), Ok(2));
    tx.write_after_single(2, 22).unwrap();
    tx.write_revisit(2, 23, 0).unwrap();
    assert_eq!(tx.read_single(2), Ok(23));
    assert!(tx.restore_writes(&[]));
    assert_eq!(tx.read_single(2), Ok(2));
    tx.write_revisit(1, 12, 0).unwrap();
    assert_eq!((tx.write_slot(0), tx.read_slot(0)), (Some(1), Some(2)));
    tx.commit_read_only().unwrap();
    assert_eq!(versions(&db), [0, 2, 0, 0, 0]);
    assert_eq!(B::into_values(db), [0, 12, 2, 3, 4]);
}

#[test]
fn paired_non_self_head_conflict_or_exhaustion_restores_earlier_locks() {
    type T = GroupedSsStm<Cyclic>;
    let mut db = T::init([1, 2, 3]);
    let mut cx = T::scratch::<1, 2>();
    for error in [LOCK, Fault::VersionExhausted] {
        if error == Fault::VersionExhausted {
            db.cells[2].version.store(u64::MAX - 1, SeqCst);
        }
        let mut tx = T::begin(&db, &mut cx).unwrap();
        assert_eq!(tx.read_single(0), Ok(1));
        tx.write_after_single(0, 11).unwrap();
        tx.write_revisit(1, 12, usize::MAX).unwrap();
        if error == LOCK {
            update(&db, &[(0, 1)]).unwrap();
        }
        let before = versions(&db);
        assert_eq!(tx.commit_read_only(), Err(error));
        assert_eq!(versions(&db), before);
        assert_eq!(values(&db), [1, 2, 3]);
    }
    T::rebase(&mut db).unwrap();
    let mut tx = T::begin(&db, &mut cx).unwrap();
    assert_eq!(tx.read_single(0), Ok(1));
    tx.write_after_single(0, 10).unwrap();
    tx.commit().unwrap();
    assert_eq!(versions(&db), [0, 0, 2]);
    assert_eq!(T::into_values(db), [10, 2, 3]);
}

struct Nodes;
impl VersionGroups for Nodes {
    const NODE_HEADS: &'static [usize] = &[0, 0, 2, 2];
}

struct Page<'a>(&'a [Cell], &'a core::cell::Cell<usize>);
impl SegmentGuard<Cell> for Page<'_> {
    type Cell<'a>
        = &'a Cell
    where
        Self: 'a;
    fn cell(&self, offset: usize) -> Option<&Cell> {
        self.1.set(self.1.get() + 1);
        self.0.get(offset)
    }
}

#[test]
fn segmented_hints_reuse_only_active_pinned_values_and_preserve_owner_reads() {
    type T = GroupedSsStm<Nodes>;
    let db = T::init([0]);
    let page = [1, 2, 3, 4].map(T::init_cell);
    let calls = core::cell::Cell::new(0);
    let mut cx = T::scratch::<2, 24>();
    let mut tx = T::begin_with_segments(&db, &mut cx, Page(&page, &calls)).unwrap();
    assert_eq!(tx.read(0), Ok(0));
    update(&db, &[(0, 1)]).unwrap();
    assert_eq!(tx.read_single(2), Err(READ));
    assert_eq!(tx.used_single, OPTIMIZED);
    tx.abort();

    // The prior read can also be a sibling of the first body read.
    let mut tx = T::begin_with_segments(&db, &mut cx, Page(&page, &calls)).unwrap();
    assert_eq!(tx.read(1), Ok(1));
    assert_eq!(tx.read_single(2), Ok(2));
    assert_eq!(tx.used_single, OPTIMIZED);
    assert_eq!((tx.read_count(), tx.group_len), (2, 1));
    calls.set(0);
    tx.write_after_single(2, 12).unwrap();
    tx.write_revisit(2, 13, 1).unwrap();
    assert_eq!(calls.get(), if OPTIMIZED { 0 } else { 2 });
    // The sibling needs an independent release pin for its unwritten head.
    calls.set(0);
    tx.commit().unwrap();
    assert_eq!(calls.get(), 3);
    assert_eq!(page[0].version.load(SeqCst), 2);
    assert_eq!(page[1].version.load(SeqCst), 0);

    // Old logical entries and unused prefetch positions are inaccessible.
    for paired in [true, false] {
        let mut tx = T::begin_with_segments(&db, &mut cx, Page(&page[..1], &calls)).unwrap();
        assert_eq!(tx.read(0), Ok(1));
        let result = if paired {
            tx.write_after_single(2, 23)
        } else {
            tx.write_revisit(2, 23, 1)
        };
        assert_eq!(result, Err(Fault::OutOfBounds));
        tx.abort();
    }
    let mut tx = T::begin_with_segments(&db, &mut cx, Page(&page, &calls)).unwrap();
    tx.prefetch_reads(&[3]);
    calls.set(0);
    tx.write_revisit(3, 23, 0).unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(tx.read_single(3), Ok(23));
    assert_eq!(tx.read_count(), 0);
    calls.set(0);
    tx.commit_read_only().unwrap();
    assert_eq!(calls.get(), 2);
    assert_eq!(page[2].version.load(SeqCst), 2);
    assert_eq!(page.map(T::into_value), [1, 13, 23, 4]);
}
