use super::*;
use crate::segmented_tests::Table;
use stm_spi::ScanDetails;

#[test]
fn pair_preserves_the_read_version_and_normal_commit_diagnostics() {
    fn exercise<const PAIR: bool>() -> (ScanDetails, Counters) {
        fn update<const PAIR: bool>(tx: &mut impl Attempt, value: u32) {
            if PAIR {
                tx.write_after_single(1, value).unwrap();
            } else {
                tx.write(1, value).unwrap();
            }
        }

        type B = SsStmWithCounters;
        let mut store = B::init([10, 20]);
        let mut cx = B::scratch::<1, 1>();
        let mut other = SsStm::scratch::<0, 1>();
        let mut tx = B::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read_single(1), Ok(20));
        let mut peer = SsStm::begin(&store, &mut other).unwrap();
        peer.write(1, 20).unwrap();
        peer.commit().unwrap();
        update::<PAIR>(&mut tx, 21);
        assert_eq!(tx.used_pair, PAIR);
        assert_eq!(tx.scratch.writes[0].read, 0);
        assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
        assert_eq!(B::last_conflict_slot(&cx), Some(1));
        assert_eq!(versions(&store), [0, 2]);

        store.cells[1].version.store(Version::MAX - 1, SeqCst);
        let mut tx = B::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read_single(1), Ok(20));
        update::<PAIR>(&mut tx, 22);
        assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        assert_eq!(versions(&store), [0, Version::MAX - 1]);
        assert_eq!(B::last_conflict_slot(&cx), None);

        B::rebase(&mut store).unwrap();
        let mut tx = B::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read_single(1), Ok(20));
        update::<PAIR>(&mut tx, 23);
        tx.commit().unwrap();
        assert_eq!(versions(&store), [0, 2]);
        assert_eq!(B::into_values(store), [10, 23]);
        (
            B::scan_details(&cx).unwrap(),
            B::take_counters(&mut cx).unwrap(),
        )
    }

    let (d, totals) = exercise::<true>();
    assert_eq!((d, totals), exercise::<false>());
    assert_eq!((d.link.calls, d.link.entries), (3, 3));
    assert_eq!((d.pending.calls, d.pending.entries), (6, 0));
    assert_eq!(totals.cas_attempts, Some(3));
    assert_eq!(totals.scanned_entries, Some(d.scanned_entries()));
}

#[test]
fn pair_keeps_the_maximum_and_restores_empty_and_nonempty_branches() {
    let store = SsStm::init([10, 20, 30]);
    let mut cx = SsStm::scratch::<2, 16>();
    let mut tx = SsStm::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read_single(1), Ok(20));
    tx.write_after_single(1, 21).unwrap();
    assert!(tx.used_pair);
    assert_eq!(tx.read(1), Ok(21));
    let mut saved = [0];
    assert_eq!(tx.save_writes(&mut saved), Some(1));
    tx.write_after_single(1, 22).unwrap();
    tx.write_after_single(2, 33).unwrap();
    assert_eq!(tx.write_count(), 2);
    assert_eq!(tx.read(1), Ok(22));
    assert_eq!(tx.read(2), Ok(33));
    assert!(tx.restore_writes(&saved));
    assert_eq!(tx.max_write_slot, 1);
    assert_eq!(tx.read(1), Ok(21));
    assert!(tx.restore_writes(&[]));
    assert_eq!(tx.max_write_slot, 0);
    assert_eq!(tx.read(1), Ok(20));
    tx.write_after_single(1, 23).unwrap();
    assert_eq!(tx.read(1), Ok(23));
    tx.commit().unwrap();
    assert_eq!(SsStm::into_values(store), [10, 23, 30]);
}

#[test]
fn pair_misses_count_checked_slots_and_keep_all_dependencies() {
    type B = SsStmWithCounters;
    let store = B::init([0; 65]);
    let mut cx = B::scratch::<2, 2>();
    let mut tx = B::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read_single(0), Ok(0));
    // Slot 64 collides with slot 0 in the membership mask.
    tx.write_after_single(64, 41).unwrap();
    assert!(!tx.used_pair);
    assert_eq!(tx.scratch.writes[0].read, usize::MAX);
    tx.abort();
    let d = B::scan_details(&cx).unwrap();
    assert_eq!((d.link.calls, d.link.entries), (1, 2));
    assert_eq!(
        B::take_counters(&mut cx).unwrap().scanned_entries,
        Some(d.scanned_entries())
    );

    let mut tx = B::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(64), Ok(0));
    assert_eq!(tx.read(0), Ok(0));
    tx.write_after_single(0, 42).unwrap();
    assert!(!tx.used_pair);
    assert_eq!(tx.scratch.writes[0].read, 1);
    let mut other = SsStm::scratch::<0, 1>();
    let mut peer = SsStm::begin(&store, &mut other).unwrap();
    peer.write(64, 3).unwrap();
    peer.commit().unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    assert_eq!(B::last_conflict_slot(&cx), Some(64));
    assert_eq!(versions(&store)[0], 0);

    // Neither a stale read nor an unconsumed prefetch is a dependency.
    let mut tx = B::begin(&store, &mut cx).unwrap();
    tx.prefetch_reads(&[64]);
    tx.write_after_single(64, 4).unwrap();
    assert!(!tx.used_pair);
    assert_eq!(tx.scratch.writes[0].read, usize::MAX);
    tx.commit().unwrap();
    let mut expected = [0; 65];
    expected[64] = 4;
    assert_eq!(B::into_values(store), expected);
}

#[test]
fn pair_rejects_invalid_slots_before_capacity_and_can_overwrite_when_full() {
    let store = SsStm::init([10, 20]);
    let mut empty = SsStm::scratch::<1, 0>();
    let mut tx = SsStm::begin(&store, &mut empty).unwrap();
    assert_eq!(tx.read_single(0), Ok(10));
    assert_eq!(
        tx.write_after_single(usize::MAX, 9),
        Err(Fault::OutOfBounds)
    );
    assert_eq!(tx.write_after_single(0, 9), Err(Fault::WriteFull));
    assert_eq!(tx.write_count(), 0);
    tx.abort();
    assert_eq!(versions(&store), [0, 0]);
    SsStm::begin(&store, &mut empty).unwrap().commit().unwrap();

    let mut cx = SsStm::scratch::<1, 1>();
    let mut tx = SsStm::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read_single(0), Ok(10));
    tx.write_after_single(0, 11).unwrap();
    tx.write_after_single(0, 12).unwrap();
    assert_eq!(tx.read(0), Ok(12));
    assert_eq!(tx.write_after_single(1, 23), Err(Fault::WriteFull));
    assert_eq!(tx.write_after_single(2, 23), Err(Fault::OutOfBounds));
    tx.abort();
    let mut tx = SsStm::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read_single(0), Ok(10));
    tx.write_after_single(0, 13).unwrap();
    tx.commit().unwrap();
    assert_eq!(SsStm::into_values(store), [13, 20]);
}

#[test]
fn pair_uses_hints_for_both_parts_of_segmented_stores() {
    let store = SsStm::init([10]);
    let cells = [[20, 30].map(SsStm::init_cell)];
    let mut cx = SsStm::scratch::<1, 1>();
    for (slot, value) in [(0, 10), (1, 20)] {
        let mut tx = SsStm::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
        assert_eq!(tx.read_single(slot), Ok(value));
        tx.write_after_single(slot, value + 1).unwrap();
        assert!(tx.used_first && tx.used_pair);
        tx.commit().unwrap();
    }
    assert_eq!(SsStm::into_values(store), [11]);
    assert_eq!(cells[0][0].value.load(SeqCst), 21);
}

#[test]
fn segmented_pair_keeps_the_prior_observation_through_read_and_commit() {
    // Slot zero models the table generation read by the owner before the body.
    let store = SsStm::init([0, 10]);
    let cells = [[20, 30].map(SsStm::init_cell)];
    let mut cx = SsStm::scratch::<2, 16>();
    let mut other = SsStm::scratch::<0, 1>();
    for slot in [1, 2] {
        let mut tx = SsStm::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
        let generation = tx.read(0).unwrap();
        let mut peer = SsStm::begin(&store, &mut other).unwrap();
        peer.write(0, generation + 1).unwrap();
        peer.commit().unwrap();
        assert_eq!(tx.read_single(slot), Err(Fault::Conflict(ReadConflict)));
        assert!(tx.used_first);
        assert_eq!(tx.read_count(), 1);
        tx.abort();
        assert_eq!(SsStm::last_conflict_slot(&cx), Some(0));

        let mut tx = SsStm::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
        assert_eq!(tx.read(0), Ok(generation + 1));
        let value = tx.read_single(slot).unwrap();
        assert_eq!((tx.read_slot(0), tx.read_slot(1)), (Some(0), Some(slot)));
        tx.write_after_single(slot, value + 1).unwrap();
        assert!(tx.used_first && tx.used_pair);
        assert_eq!(tx.scratch.writes[0].read, 1);
        assert_eq!(tx.max_write_slot, slot);
        assert_eq!(tx.read_single(slot), Ok(value + 1));
        let mut peer = SsStm::begin(&store, &mut other).unwrap();
        peer.write(0, generation + 2).unwrap();
        peer.commit().unwrap();
        assert_eq!(tx.commit_read_only(), Err(Fault::Conflict(Validation)));
        assert_eq!(SsStm::last_conflict_slot(&cx), Some(0));

        let mut retry = SsStm::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
        assert_eq!(retry.read(0), Ok(generation + 2));
        assert_eq!(retry.read_single(slot), Ok(value));
        retry.write_after_single(slot, value + 2).unwrap();
        retry.commit().unwrap();
    }
    assert_eq!(versions(&store), [8, 2]);
    assert_eq!(cells[0][0].version.load(SeqCst), 2);
    assert_eq!(SsStm::into_values(store), [4, 12]);
    assert_eq!(cells.map(|s| s.map(SsStm::into_value)), [[22, 30]]);
}

#[test]
fn segmented_wrong_hints_respect_aliases_bounds_and_the_pinned_table() {
    let store = SsStm::init([1]);
    let cells = [[20, 30], [40, 50]].map(|s| s.map(SsStm::init_cell));
    let mut short = SsStm::scratch::<1, 0>();
    let mut tx = SsStm::begin_with_segments(&store, &mut short, Table(&cells[..1])).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    assert_eq!(tx.read_single(1), Ok(20));
    assert_eq!(tx.read_count(), 1);
    assert_eq!(tx.read_single(2), Err(Fault::ReadFull));
    tx.abort();
    for (slot, fault) in [(1, Fault::WriteFull), (3, Fault::OutOfBounds)] {
        let mut tx = SsStm::begin_with_segments(&store, &mut short, Table(&cells[..1])).unwrap();
        assert_eq!(tx.read_single(1), Ok(20));
        assert_eq!(tx.write_after_single(slot, 9), Err(fault));
        tx.abort();
    }

    let mut cx = SsStm::scratch::<2, 1>();
    let mut tx = SsStm::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
    assert_eq!(tx.read(3), Ok(40));
    assert_eq!(tx.read_single(0), Ok(1));
    tx.write_after_single(3, 41).unwrap();
    assert!(!tx.used_pair);
    assert_eq!(tx.scratch.writes[0].read, 0);
    tx.commit().unwrap();
    let mut tx = SsStm::begin_with_segments(&store, &mut cx, Table(&cells[..1])).unwrap();
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read_single(3), Err(Fault::OutOfBounds));
    tx.abort();
    let mut tx = SsStm::begin_with_segments(&store, &mut cx, Table(&cells[..1])).unwrap();
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.write_after_single(3, 42), Err(Fault::OutOfBounds));
    tx.abort();
    let mut tx = SsStm::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
    assert_eq!(tx.read_single(3), Ok(41));
    tx.commit_read_only().unwrap();
    assert_eq!(SsStm::into_values(store), [1]);
    assert_eq!(
        cells.map(|s| s.map(SsStm::into_value)),
        [[20, 30], [41, 50]]
    );
}
