use super::*;

#[cfg(feature = "ss-ordered")]
#[test]
fn long_prefix_reuse_obeys_hints_and_links_only_the_exact_live_slot() {
    type B = SsStmWithCounters;
    let db = B::init(core::array::from_fn::<_, 129, _>(|i| i as u32));
    db.cells[64].version.store(4, SeqCst);
    let mut scratch = B::scratch::<18, 16>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    let mut hints = core::array::from_fn::<_, 18, _>(|i| i);
    hints[16] = 0;
    hints[17] = 128;
    tx.prefetch_reads(&hints);
    for i in 0..16 {
        assert_eq!(tx.read(i), Ok(i as u32));
    }
    assert_eq!(tx.read(0), Ok(0));
    // A failed position prediction drops the remaining hint, even on reuse.
    let mut cursor = 1;
    let mut last = usize::MAX;
    assert_eq!(tx.read_revisit_at(0, &mut cursor, &mut last), Ok(0));
    assert_eq!(last, 0);
    // Neither the bit for 0 nor the unused hint for 128 denotes a live read.
    assert_eq!(tx.read(128), Ok(128));
    assert_eq!(tx.read(64), Ok(64));
    assert_eq!(tx.read_revisit_at(64, &mut cursor, &mut last), Ok(64));
    assert_eq!(last, 17);
    tx.write_revisit(64, 9, last).unwrap();
    assert_eq!(tx.read_revisit_at(64, &mut cursor, &mut last), Ok(9));
    assert_eq!(last, usize::MAX);
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.slot_first, d.slot_hits, d.slot_collisions), (18, 3, 2));
    assert_eq!((d.prefetched, d.position_hits, d.link.entries), (17, 0, 1));
    let reuse = cfg!(feature = "ss-pair-ro");
    assert_eq!(d.rereads, if reuse { 2 } else { 0 });
    assert_eq!(d.revalidate.calls, 4 - d.rereads);
    assert_eq!(versions(&db)[64], 6);
    assert_eq!(B::into_values(db)[64], 9);
}

#[cfg(feature = "ss-ordered")]
#[test]
fn duplicated_read_links_the_actual_slot_independently_of_the_next_prediction() {
    type B = SsStmWithCounters;
    let db = B::init(core::array::from_fn::<_, 129, _>(|i| i as u32));
    db.cells[64].version.store(4, SeqCst);
    let mut scratch = B::scratch::<4, 16>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(2), Ok(2));
    let mut cursor = tx.read_prefix_len();
    for slot in [0, 64, 0, 1] {
        assert_eq!(tx.read(slot), Ok(slot as u32));
    }
    let mut last = usize::MAX;
    // Slots 0 and 64 collide in the mask. The second 0 is behind the prediction.
    for (slot, index) in [(0, 1), (64, 2), (0, 1)] {
        assert_eq!(
            tx.read_revisit_at(slot, &mut cursor, &mut last),
            Ok(slot as u32)
        );
        assert_eq!(last, index);
    }
    assert_eq!(cursor, 4);
    tx.write_revisit(0, 7, last).unwrap();
    assert_eq!(tx.read_revisit_at(0, &mut cursor, &mut last), Ok(7));
    assert_eq!(last, usize::MAX);
    assert_eq!(tx.read_revisit_at(1, &mut cursor, &mut last), Ok(1));
    assert_eq!((cursor, last), (6, 3));
    cursor = usize::MAX;
    assert_eq!(tx.read_revisit_at(64, &mut cursor, &mut last), Ok(64));
    assert_eq!((cursor, last), (usize::MAX, 2));
    assert_eq!(
        tx.read_revisit_at(128, &mut cursor, &mut last),
        Err(Fault::ReadFull)
    );
    assert_eq!(last, usize::MAX);
    tx.abort();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!(d.position_hits, 2);
    assert_eq!(d.link.entries, 1);
    assert_eq!(
        B::take_counters(&mut scratch).unwrap().cas_attempts,
        Some(0)
    );

    let mut retry = B::begin(&db, &mut scratch).unwrap();
    cursor = 2;
    retry.prefetch_reads(&[64, 1]);
    assert_eq!(retry.read_revisit_at(64, &mut cursor, &mut last), Ok(64));
    assert_eq!(last, 0);
    assert_eq!(retry.read_prefix_len(), 1);
    retry.commit().unwrap();
    assert_eq!(B::scan_details(&scratch).unwrap().position_hits, 0);
    assert_eq!(B::into_values(db), core::array::from_fn(|i| i as u32));
}

#[cfg(feature = "ss-ordered")]
#[test]
fn increasing_destinations_skip_pending_scans_and_link_once_per_write() {
    type B = SsStmWithCounters;
    let db = B::init([0; 17]);
    let mut scratch = B::scratch::<16, 16>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    for slot in 0..16 {
        assert_eq!(tx.read(slot), Ok(0));
    }
    let mut cursor = 0;
    let mut last = usize::MAX;
    for slot in 0..16 {
        assert_eq!(tx.read_revisit_at(slot, &mut cursor, &mut last), Ok(0));
        tx.write_revisit(slot, 1, last).unwrap();
    }
    // Equality with the maximum must still find the last pending entry.
    tx.write(15, 2).unwrap();
    assert_eq!(tx.read_revisit_next(15, &mut cursor), Ok(2));
    assert_eq!(tx.write_revisit(16, 3, 0), Err(Fault::WriteFull));
    tx.abort();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.pending.calls, d.pending.entries), (51, 32));
    assert_eq!((d.link.calls, d.link.entries), (16, 16));
    assert_eq!(d.position_hits, 16);
    let counts = B::take_counters(&mut scratch).unwrap();
    assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
    assert_eq!(counts.cas_attempts, Some(0));
    assert_eq!(versions(&db), [0; 17]);
    assert_eq!(db.cells.each_ref().map(|c| c.value.load(SeqCst)), [0; 17]);

    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.write(4, 7).unwrap();
    tx.write_revisit(0, 8, usize::MAX).unwrap();
    let mut saved = [0; 2];
    assert_eq!(tx.save_writes(&mut saved), Some(2));
    tx.write(10, 9).unwrap();
    tx.write_revisit(4, 10, 0).unwrap();
    assert!(tx.restore_writes(&saved));
    assert_eq!(tx.read(10), Ok(0));
    assert_eq!(tx.read(4), Ok(7));
    assert_eq!(tx.read(0), Ok(8));
    assert!(tx.restore_writes(&[]));
    tx.write(0, 11).unwrap();
    assert_eq!(tx.read(1), Ok(0));
    tx.commit().unwrap();
    // Only the out-of-order insert, overwrite and two pending reads scan.
    assert_eq!(
        B::scan_details(&scratch).unwrap().pending.entries,
        1 + 1 + 1 + 2
    );
    let mut expected = [0; 17];
    expected[0] = 11;
    assert_eq!(B::into_values(db), expected);
}

#[cfg(feature = "ss-ordered")]
#[test]
fn short_logs_still_scan_pending_writes_but_use_the_read_position() {
    type B = SsStmWithCounters;
    let db = B::init([1, 2, 3]);
    let mut scratch = B::scratch::<2, 15>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(2));
    tx.write(0, 4).unwrap();
    let (mut cursor, mut last) = (0, usize::MAX);
    assert_eq!(tx.read_revisit_at(2, &mut cursor, &mut last), Ok(3));
    assert_eq!((cursor, last), (1, 1));
    tx.write_revisit(2, 5, last).unwrap();
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.pending.entries, d.link.entries), (2, 1));
    assert_eq!(B::into_values(db), [4, 2, 5]);
}

#[test]
fn segmented_revisits_use_positions_only_with_pair_ro_and_validate_new_reads() {
    use crate::segmented_tests::Table;
    type B = SsStmWithCounters;
    let db = B::init([1]);
    let cells = [[2, 3].map(B::init_cell)];
    let mut scratch = B::scratch::<3, 16>();
    let mut tx = B::begin_with_segments(&db, &mut scratch, Table(&cells)).unwrap();
    assert_eq!(tx.read_single(0), Ok(1));
    let optimized = cfg!(feature = "ss-pair-ro");
    assert_eq!(tx.used_first, optimized);
    assert_eq!(tx.read(1), Ok(2));
    tx.write_revisit(0, 4, 0).unwrap();
    tx.write_revisit(1, 5, 1).unwrap();
    let (mut cursor, mut last) = (1, 0);
    assert_eq!(tx.read_revisit_at(1, &mut cursor, &mut last), Ok(5));
    assert_eq!((cursor, last), (2, usize::MAX));
    assert!(tx.restore_writes(&[]));
    let mut other = B::scratch::<0, 1>();
    let mut writer = B::begin(&db, &mut other).unwrap();
    writer.write(0, 7).unwrap();
    writer.commit().unwrap();
    // Reusing a validated observation can keep the old snapshot. Extending
    // the snapshot must detect the concurrent change to a different slot.
    cursor = 1;
    last = 1;
    let revisit = tx.read_revisit_at(1, &mut cursor, &mut last);
    if optimized {
        assert_eq!(revisit, Ok(2));
        assert_eq!((cursor, last), (2, 1));
        assert_eq!(tx.read(2), Err(Fault::Conflict(ReadConflict)));
    } else {
        assert_eq!(revisit, Err(Fault::Conflict(ReadConflict)));
        assert_eq!((cursor, last), (2, usize::MAX));
    }
    tx.abort();
    assert_eq!(B::last_conflict_slot(&scratch), Some(0));
    let d = B::scan_details(&scratch).unwrap();
    let hits = u64::from(optimized);
    assert_eq!((d.position_hits, d.rereads), (hits, hits));
    assert_eq!((d.pending.entries, d.link.entries), (3 - hits, 3 - hits));
    assert_eq!((d.revalidate.calls, d.revalidate.entries), (3, 2));

    let mut retry = B::begin_with_segments(&db, &mut scratch, Table(&cells)).unwrap();
    assert_eq!(retry.read(0), Ok(7));
    assert_eq!(retry.read(1), Ok(2));
    cursor = 1;
    last = 1;
    assert_eq!(retry.read_revisit_at(1, &mut cursor, &mut last), Ok(2));
    assert_eq!((cursor, last), (2, if optimized { 1 } else { usize::MAX }));
    retry.commit_read_only().unwrap();
    assert_eq!(B::into_values(db), [7]);
    assert_eq!(cells.map(|s| s.map(B::into_value)), [[2, 3]]);
}

#[cfg(feature = "ss-ordered")]
#[test]
fn blind_writes_need_no_observation_and_out_of_bounds_still_fails_first() {
    let db = SsStm::init([1]);
    let mut scratch = SsStm::scratch::<0, 1>();
    for invalid_read in [true, false] {
        let mut tx = SsStm::begin(&db, &mut scratch).unwrap();
        tx.write_revisit(0, 2, 0).unwrap();
        let (mut cursor, mut last) = (0, 0);
        assert_eq!(tx.read_revisit_at(0, &mut cursor, &mut last), Ok(2));
        assert_eq!((cursor, last, tx.read_count()), (1, usize::MAX, 0));
        if invalid_read {
            last = 0;
            assert_eq!(
                tx.read_revisit_at(usize::MAX, &mut cursor, &mut last),
                Err(Fault::OutOfBounds)
            );
            assert_eq!((cursor, last), (2, usize::MAX));
        } else {
            assert_eq!(tx.write_revisit(1, 3, 0), Err(Fault::OutOfBounds));
        }
        tx.abort();
        assert_eq!(versions(&db), [0]);
        assert_eq!(db.cells[0].value.load(SeqCst), 1);
    }
    let mut retry = SsStm::begin(&db, &mut scratch).unwrap();
    retry.write_revisit(0, 4, usize::MAX).unwrap();
    retry.commit().unwrap();
    assert_eq!(SsStm::into_values(db), [4]);
}

#[cfg(feature = "ss-ordered")]
#[test]
fn write_positions_check_identity_and_active_prefix_before_linking() {
    type B = SsStmWithCounters;
    for (position, entries) in [(1, 1), (0, 3), (2, 2), (usize::MAX, 2)] {
        let db = B::init([0; 65]);
        let mut scratch = B::scratch::<2, 16>();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(0));
        assert_eq!(tx.read(64), Ok(0));
        tx.write(0, 5).unwrap();
        tx.write_revisit(64, 6, position).unwrap();
        tx.write_revisit(64, 7, 0).unwrap();
        assert_eq!(tx.read(64), Ok(7));
        let mut peer = B::scratch::<0, 1>();
        let mut writer = B::begin(&db, &mut peer).unwrap();
        writer.write(64, 1).unwrap();
        writer.commit().unwrap();
        assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
        assert_eq!(B::last_conflict_slot(&scratch), Some(64));
        assert_eq!(versions(&db)[0], 0);
        let d = B::scan_details(&scratch).unwrap();
        assert_eq!((d.link.calls, d.link.entries), (2, 1 + entries));
        assert_eq!(
            B::take_counters(&mut scratch).unwrap().cas_attempts,
            Some(2)
        );

        // Slot 64 collides with 0 in the mask. Neither the stale entry nor
        // an unused prefetch at position 1 can turn a blind write into a CAS
        // against an earlier version.
        for prefetch in [false, true] {
            let mut retry = B::begin(&db, &mut scratch).unwrap();
            if prefetch {
                retry.prefetch_reads(&[0, 64]);
            }
            assert_eq!(retry.read(0), Ok(0));
            let mut writer = B::begin(&db, &mut peer).unwrap();
            writer.write(64, 2).unwrap();
            writer.commit().unwrap();
            retry.write_revisit(64, 3, 1).unwrap();
            retry.commit().unwrap();
        }
        let mut expected = [0; 65];
        expected[64] = 3;
        assert_eq!(B::into_values(db), expected);
    }
}

#[test]
fn ordered_cursor_advances_through_pending_reads_and_falls_back_on_misses() {
    type B = SsStmWithCounters;
    let db = B::init(core::array::from_fn::<_, 129, _>(|i| i as u32));
    db.cells[64].version.store(4, SeqCst);
    let mut scratch = B::scratch::<3, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(1));
    let mut cursor = tx.read_prefix_len();
    assert_eq!(cursor, 1);
    assert_eq!(tx.read(0), Ok(0));
    assert_eq!(tx.read(64), Ok(64));
    tx.write(0, 7).unwrap();
    assert_eq!(tx.read_revisit_next(0, &mut cursor), Ok(7));
    assert_eq!(tx.read_revisit_next(64, &mut cursor), Ok(64));
    assert_eq!(cursor, 3);
    // The duplicate goes beyond the prefix. A wrong in-range position
    // collides in the mask but must not supply slot 0's version for 64.
    assert_eq!(tx.read_revisit_next(64, &mut cursor), Ok(64));
    cursor = 1;
    assert_eq!(tx.read_revisit_next(64, &mut cursor), Ok(64));
    cursor = usize::MAX;
    assert_eq!(tx.read_revisit_next(64, &mut cursor), Ok(64));
    assert_eq!(cursor, usize::MAX);
    cursor = 1;
    assert_eq!(tx.read_revisit_next(128, &mut cursor), Err(Fault::ReadFull));
    assert_eq!(cursor, 2);
    tx.abort();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.position_hits, d.slot_collisions), (1, 2));
    // Initial collision, hit, three duplicates, then a failed new read.
    assert_eq!(d.slot.entries, 2 + 1 + 3 + 4 + 3 + 4);
    assert_eq!(d.rereads, if cfg!(feature = "ss-pair-ro") { 4 } else { 1 });
    let counts = B::take_counters(&mut scratch).unwrap();
    assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
    assert_eq!(counts.cas_attempts, Some(0));

    // The stale slot 64 at position 2 is outside the new active prefix.
    let mut next = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(next.read_revisit_next(64, &mut cursor), Ok(64));
    assert_eq!(next.read_prefix_len(), 1);
    assert_eq!(next.read(0), Ok(0));
    next.commit().unwrap();
    assert_eq!(B::scan_details(&scratch).unwrap().position_hits, 0);
    assert_eq!(B::into_values(db), core::array::from_fn(|i| i as u32));
}

#[test]
fn positions_ignore_prefetch_tail_and_retain_dependencies_after_branch_restore() {
    type B = SsStmWithCounters;
    let db = B::init([10, 20, 30]);
    let mut scratch = B::scratch::<2, 2>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 1]);
    let mut cursor = tx.read_prefix_len();
    assert_eq!(cursor, 0);
    assert_eq!(tx.read_revisit_next(0, &mut cursor), Ok(10));
    assert_eq!(tx.read_slot(0), Some(0));
    tx.write(2, 31).unwrap();
    let mut saved = [0];
    assert_eq!(tx.save_writes(&mut saved), Some(1));
    assert_eq!(tx.read_revisit_next(1, &mut cursor), Ok(20));
    tx.write(1, 21).unwrap();
    assert!(tx.restore_writes(&saved));
    assert_eq!(tx.read_prefix_len(), 2);
    cursor = 1;
    assert_eq!(tx.read_revisit_next(1, &mut cursor), Ok(20));
    let mut other = B::scratch::<0, 1>();
    let mut writer = B::begin(&db, &mut other).unwrap();
    writer.write(1, 22).unwrap();
    writer.commit().unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    assert_eq!(versions(&db), [0, 2, 0]);
    assert_eq!(B::last_conflict_slot(&scratch), Some(1));
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!(
        (d.position_hits, d.slot.entries, d.revalidate.calls),
        (1, 1, 0)
    );
    let mut next = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(next.read(1), Ok(22));
    next.write(2, 32).unwrap();
    next.commit().unwrap();
    assert_eq!(B::into_values(db), [10, 22, 32]);
}
