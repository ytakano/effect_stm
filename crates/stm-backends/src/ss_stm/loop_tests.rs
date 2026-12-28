use super::*;
use LoopRead::{Direct, Indirect};

type B = SsStmWithCounters;

const fn direct(base: usize, len: usize, start: u32, stride: u32) -> LoopRead {
    Direct {
        base,
        len,
        start,
        stride,
    }
}

const fn indirect(source: usize, mask: u32) -> LoopRead {
    Indirect {
        base: 2,
        len: 2,
        source,
        mask,
    }
}

const ADDRESSES: LoopRead = direct(0, 2, 0, 1);
const VALUES: LoopRead = indirect(0, 1);
const LANES: &[LoopRead] = &[ADDRESSES, VALUES];

fn update<const N: usize>(db: &Store<N>, slot: usize, value: u32) {
    let mut scratch = B::scratch::<0, 1>();
    let mut writer = B::begin(db, &mut scratch).unwrap();
    writer.write(slot, value).unwrap();
    writer.commit().unwrap();
}

#[test]
fn indirect_predictions_use_the_direct_lane_in_each_row_and_stop_at_capacity() {
    let db = B::init([0x81, 0, 10, 20]);
    let mut scratch = B::scratch::<4, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_loop(0..u32::MAX, LANES);
    assert_eq!(tx.read_count(), 0);
    assert_eq!(tx.read_slot(0), None);
    for (slot, value) in [(0, 0x81), (3, 20), (1, 0), (2, 10)] {
        assert_eq!(tx.read(slot), Ok(value));
    }
    tx.write(3, 21).unwrap();
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.loop_prepared, d.predictions, d.prefetched), (4, 2, 4));
    assert_eq!((d.revalidate.calls, d.finalize.entries), (0, 4));

    let mut scratch = B::scratch::<1, 0>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_loop(0..u32::MAX, LANES);
    assert_eq!(tx.read(0), Ok(0x81));
    assert_eq!(tx.read(3), Err(Fault::ReadFull));
    tx.abort();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.loop_prepared, d.predictions, d.prefetched), (1, 0, 1));
    assert_eq!(B::into_values(db), [0x81, 0, 10, 21]);
}

#[test]
fn prediction_never_replaces_the_source_or_target_version_check() {
    for (slot, value) in [(0, 0), (0, 1), (3, 20), (3, 21)] {
        let db = B::init([1, 0, 10, 20]);
        let mut scratch = B::scratch::<2, 1>();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        tx.prefetch_loop(0..1, LANES);
        tx.write(1, 99).unwrap();
        if slot == 3 {
            assert_eq!(tx.read(0), Ok(1));
        }
        update(&db, slot, value);
        assert_eq!(tx.read(slot), Err(Fault::Conflict(ReadConflict)));
        tx.abort();
        assert_eq!(B::last_conflict_slot(&scratch), Some(slot));
        assert_eq!(
            B::scan_details(&scratch).unwrap().prefetched,
            u64::from(slot == 3)
        );
        let mut next = B::begin(&db, &mut scratch).unwrap();
        next.prefetch_loop(0..1, LANES);
        let index = next.read(0).unwrap();
        let mut expected = [1, 0, 10, 20];
        expected[slot] = value;
        assert_eq!(index, expected[0]);
        let target = 2 + index as usize;
        assert_eq!(next.read(target), Ok(expected[target]));
        next.commit().unwrap();
        assert_eq!(B::into_values(db), expected);
    }
}

#[test]
fn a_miss_discards_the_tail_and_a_new_read_revalidates_the_prefix() {
    let db = B::init([1, 0, 10, 20]);
    let mut scratch = B::scratch::<4, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_loop(0..2, LANES);
    assert_eq!(tx.read(0), Ok(1));
    update(&db, 3, 21);
    // Slot 2 is out of order, so the unused version of 3 must be discarded.
    assert_eq!(tx.read(2), Ok(10));
    assert_eq!(tx.read(3), Ok(21));
    update(&db, 0, 0);
    assert_eq!(tx.read(1), Err(Fault::Conflict(ReadConflict)));
    tx.abort();
    assert_eq!(B::last_conflict_slot(&scratch), Some(0));
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.prefetched, d.revalidate.calls), (1, 3));

    // Neither an unused hint nor a read of a pending write is a dependency.
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_loop(0..2, LANES);
    tx.write(0, 7).unwrap();
    assert_eq!(tx.read(0), Ok(7));
    assert!(tx.restore_writes(&[]));
    assert_eq!(tx.read_count(), 0);
    update(&db, 0, 1);
    tx.write(1, 2).unwrap();
    tx.commit().unwrap();
    assert_eq!(B::into_values(db), [1, 2, 10, 21]);
}

#[test]
fn invalid_hints_and_locked_versions_stop_at_the_first_unusable_lane() {
    let db = B::init([3, 0, 10, 20]);
    let mut scratch = B::scratch::<4, 0>();
    let mut holder = B::scratch::<0, 1>();
    let mut lock = B::begin(&db, &mut holder).unwrap();
    lock.write(3, 9).unwrap();
    lock.prepare().unwrap();
    for (lane, loads) in [
        (direct(4, 1, 0, 1), 0),
        (direct(usize::MAX, 2, 1, 1), 0),
        (direct(1, 1, 1, 1), 0),
        (indirect(2, 1), 0),
        (indirect(usize::MAX, 1), 0),
        (indirect(0, u32::MAX), 1),
        (VALUES, 1),
    ] {
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        tx.prefetch_loop(0..u32::MAX, &[]);
        tx.prefetch_loop(0..0, LANES);
        tx.prefetch_loop(0..u32::MAX, &[ADDRESSES, lane, ADDRESSES]);
        assert_eq!(tx.read(0), Ok(3));
        assert_eq!(tx.read(1), Ok(0));
        tx.commit().unwrap();
        assert_eq!(B::last_conflict_slot(&scratch), None);
        let d = B::scan_details(&scratch).unwrap();
        assert_eq!(
            (d.loop_prepared, d.predictions, d.prefetched),
            (1, loads, 1)
        );
        B::take_counters(&mut scratch);
    }
    lock.abort();
    assert_eq!(versions(&db), [0; 4]);
    assert_eq!(B::into_values(db), [3, 0, 10, 20]);
}

#[test]
fn overflow_and_indirect_chains_cannot_wrap_to_valid_slots() {
    let db = B::init([0, 0, 0, 1]);
    let mut zero = B::scratch::<0, 0>();
    let mut tx = B::begin(&db, &mut zero).unwrap();
    tx.prefetch_loop(0..u32::MAX, LANES);
    assert_eq!(tx.read(0), Err(Fault::ReadFull));
    tx.abort();
    assert_eq!(B::scan_details(&zero).unwrap().loop_prepared, 0);

    let mut scratch = B::scratch::<4, 0>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.predict_slot(1, 0, &[], direct(0, 1, u32::MAX, 1)), None);
    assert_eq!(tx.predict_slot(1 << 31, 0, &[], direct(0, 1, 0, 2)), None);
    tx.prefetch_loop(0..1, &[ADDRESSES, VALUES, indirect(1, 1), ADDRESSES]);
    assert_eq!(tx.read(0), Ok(0));
    assert_eq!(tx.read(2), Ok(0));
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.loop_prepared, d.predictions, d.prefetched), (2, 1, 2));
}

#[test]
fn a_loop_hint_cannot_replace_an_existing_prefix_or_run_on_segments() {
    use crate::segmented_tests::Table;
    let db = B::init([1, 0, 10, 20]);
    let mut scratch = B::scratch::<4, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[2]);
    tx.prefetch_loop(0..1, LANES);
    assert_eq!(tx.read(2), Ok(10));
    tx.prefetch_loop(0..1, LANES);
    tx.commit().unwrap();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.write(0, 0).unwrap();
    tx.prefetch_loop(0..1, LANES);
    tx.abort();
    let cells = [[5, 6].map(B::init_cell)];
    let mut tx = B::begin_with_segments(&db, &mut scratch, Table(&cells)).unwrap();
    tx.prefetch_loop(0..1, LANES);
    assert_eq!(tx.read(4), Ok(5));
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.loop_prepared, d.predictions, d.prefetched), (0, 0, 1));
    assert_eq!(B::into_values(db), [1, 0, 10, 20]);
}

#[test]
fn extension_uses_consumed_positions_but_validates_only_distinct_observations() {
    let db = B::init([1, 1, 0, 0, 10, 20]);
    let lanes = [
        direct(0, 4, 0, 1),
        Indirect {
            base: 4,
            len: 2,
            source: 0,
            mask: 1,
        },
    ];
    let mut scratch = B::scratch::<7, 0>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_loop(0..1, &lanes);
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read(5), Ok(20));
    tx.prefetch_loop(1..2, &lanes);
    assert_eq!(tx.read(1), Ok(1));
    assert_eq!(tx.read(5), Ok(20));
    assert_eq!(tx.read_count(), 3);
    // Four consumed hints but only three retained reads. The last batch
    // fits three of its four words and still requires one validation pass.
    tx.prefetch_loop(2..4, &lanes);
    assert_eq!(tx.read(2), Ok(0));
    assert_eq!(tx.read(4), Ok(10));
    assert_eq!(tx.read(3), Ok(0));
    for (i, slot) in [0, 5, 1, 2, 4, 3].into_iter().enumerate() {
        assert_eq!(tx.read_slot(i), Some(slot));
    }
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.loop_prepared, d.predictions, d.prefetched), (7, 3, 7));
    assert_eq!(
        (d.loop_extensions, d.revalidate.calls, d.revalidate.entries),
        (2, 2, 5)
    );
}

#[test]
fn a_failed_partial_extension_is_invisible_until_a_real_read() {
    for stop in [true, false] {
        let db = B::init([1, 0, 10, 20]);
        let mut scratch = B::scratch::<3, 1>();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        tx.prefetch_loop(0..1, LANES);
        assert_eq!(tx.read(0), Ok(1));
        assert_eq!(tx.read(3), Ok(20));
        update(&db, 3, 20);
        // A same-value update invalidates the prefix. Only slot 1 fits,
        // so returning early on capacity must not leave its hint usable.
        tx.prefetch_loop(1..2, LANES);
        assert_eq!(tx.read_count(), 2);
        if stop {
            tx.commit().unwrap();
            assert_eq!(B::last_conflict_slot(&scratch), None);
        } else {
            tx.write(2, 99).unwrap();
            assert_eq!(tx.read(1), Err(Fault::Conflict(ReadConflict)));
            tx.abort();
            assert_eq!(B::last_conflict_slot(&scratch), Some(3));
        }
        let d = B::scan_details(&scratch).unwrap();
        assert_eq!(
            (d.loop_extensions, d.loop_prepared, d.prefetched),
            (1, 3, 2)
        );
        assert_eq!(d.revalidate.calls, if stop { 1 } else { 2 });
        assert_eq!(d.revalidate.entries, 2 * d.revalidate.calls);
        let counts = B::take_counters(&mut scratch).unwrap();
        assert_eq!(counts.validations, Some(d.revalidate.calls));
        assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
        let mut next = B::begin(&db, &mut scratch).unwrap();
        next.prefetch_loop(0..1, LANES);
        assert_eq!(next.read(0), Ok(1));
        assert_eq!(next.read(3), Ok(20));
        next.write(1, 7).unwrap();
        next.commit().unwrap();
        assert_eq!(versions(&db), [0, 2, 0, 2]);
        assert_eq!(B::into_values(db), [1, 7, 10, 20]);
    }
}

#[test]
fn invalid_ranges_and_a_discarded_tail_cannot_restart_the_prefetch() {
    let db = B::init([1, 0, 10, 20]);
    let mut scratch = B::scratch::<4, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_loop(1..2, LANES);
    tx.prefetch_loop(0..1, LANES);
    assert_eq!(tx.read(0), Ok(1));
    tx.prefetch_loop(1..2, LANES);
    assert_eq!(tx.read(3), Ok(20));
    tx.prefetch_loop(0..2, LANES);
    tx.prefetch_loop(1..1, LANES);
    tx.prefetch_loop(core::ops::Range { start: 1, end: 0 }, LANES);
    tx.prefetch_loop(1..2, &[ADDRESSES]);
    tx.prefetch_loop((u32::MAX - 1)..u32::MAX, LANES);
    tx.write(2, 11).unwrap();
    tx.prefetch_loop(1..2, LANES);
    assert!(tx.restore_writes(&[]));
    // Invalid first lane prepares nothing, so no validation is due.
    tx.prefetch_loop(1..2, &[VALUES, ADDRESSES]);
    assert_eq!((tx.next, tx.end, tx.read_count()), (2, 2, 2));
    tx.prefetch_loop(1..2, LANES);
    assert_eq!((tx.next, tx.end), (2, 4));
    assert_eq!(tx.read(0), Ok(1));
    tx.prefetch_loop(1..2, LANES);
    assert_eq!(tx.read(1), Ok(0));
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!(
        (d.loop_extensions, d.loop_prepared, d.prefetched),
        (1, 4, 2)
    );
    assert_eq!(B::into_values(db), [1, 0, 10, 20]);
}
