use super::*;
use crate::atomic::Step;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use stm_spi::ConflictReason::{Read as ReadConflict, Validation, WriteLock};

#[cfg(feature = "ss-loop-prefetch")]
#[path = "loop_tests.rs"]
mod loop_tests;

#[test]
fn layout_audit_addresses_match_the_actual_store() {
    use core::ptr::from_ref;
    let store = SsStm::init([0; 3]);
    let base = from_ref(&store).addr();
    for (i, cell) in store.cells.iter().enumerate() {
        assert_eq!(
            SsStm::cell_offsets::<3>(i),
            Some((
                from_ref(&cell.value).addr() - base,
                Some(from_ref(&cell.version).addr() - base)
            ))
        );
    }
    assert_eq!(SsStm::cell_offsets::<0>(0), None);
    assert_eq!(SsStm::cell_offsets::<3>(usize::MAX), None);
}

fn versions<const N: usize>(store: &Store<N>) -> [Version; N] {
    store.cells.each_ref().map(|cell| cell.version.load(SeqCst))
}

fn replace_pair(store: &Store<2>) {
    let mut scratch = SsStm::scratch::<0, 2>();
    let mut writer = SsStm::begin(store, &mut scratch).unwrap();
    writer.write(0, 30).unwrap();
    writer.write(1, 70).unwrap();
    writer.commit().unwrap();
}

#[test]
fn ordered_prefetch_reads_versions_only_and_locks_from_observed_versions() {
    use super::version::{Cas, Load, Store};
    use Step::{Candidate, Store as StoreValue};
    struct Trace;
    static INDEX: AtomicUsize = AtomicUsize::new(0);
    static MISMATCH: AtomicBool = AtomicBool::new(false);
    const HIGH: Version = 1 << (Version::BITS / 2);
    const EXPECTED: &[Step] = &[
        Load(HIGH - 2),
        Load(HIGH + 4),
        Candidate(0, 60),
        Load(HIGH - 2),
        Candidate(1, 40),
        Load(HIGH + 4),
        Cas(Ok(HIGH - 2)),
        Cas(Ok(HIGH + 4)),
        StoreValue(30),
        StoreValue(70),
        Store(HIGH),
        Store(HIGH + 6),
    ];
    impl Observer for Trace {
        fn step(step: Step) {
            if EXPECTED.get(INDEX.fetch_add(1, SeqCst)) != Some(&step) {
                MISMATCH.store(true, SeqCst);
            }
        }
    }
    let store = SsStm::init([60, 40]);
    store.cells[0].version.store(HIGH - 2, SeqCst);
    store.cells[1].version.store(HIGH + 4, SeqCst);
    let mut scratch = SsStm::scratch::<2, 2>();
    let mut tx = Bounded::<Trace, History>::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 1]);
    let prefetched = INDEX.load(SeqCst);
    assert_eq!(tx.read(0), Ok(60));
    assert_eq!(tx.read(1), Ok(40));
    tx.write(1, 70).unwrap();
    tx.write(0, 30).unwrap();
    tx.commit().unwrap();
    assert_eq!(prefetched, 2);
    assert!(!MISMATCH.load(SeqCst));
    assert_eq!(INDEX.load(SeqCst), EXPECTED.len());
    assert_eq!(SsStm::into_values(store), [30, 70]);
}

#[test]
fn mixed_observations_fail_before_return_even_with_late_or_reordered_hints() {
    for hints in [&[0, 1][..], &[0], &[], &[1, 0]] {
        let store = SsStm::init([60, 40]);
        let mut scratch = SsStm::scratch::<2, 1>();
        let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
        tx.prefetch_reads(hints);
        assert_eq!(tx.read(0), Ok(60));
        tx.write(0, 10).unwrap();
        replace_pair(&store);
        tx.prefetch_reads(&[1]);
        assert_eq!(tx.read(1), Err(Fault::Conflict(ReadConflict)));
        tx.abort();
        let mut retry = SsStm::begin(&store, &mut scratch).unwrap();
        retry.prefetch_reads(&[0, 1]);
        assert_eq!(retry.read(0), Ok(30));
        assert_eq!(retry.read(1), Ok(70));
        retry.commit().unwrap();
        assert_eq!(versions(&store), [2, 2]);
        assert_eq!(SsStm::into_values(store), [30, 70]);
    }
}

#[test]
fn repeated_read_rejects_a_changed_version_with_or_without_a_second_hint() {
    for hints in [&[0, 0][..], &[0]] {
        let store = SsStm::init([1]);
        let mut scratch = SsStm::scratch::<2, 0>();
        let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
        tx.prefetch_reads(hints);
        assert_eq!(tx.read(0), Ok(1));

        let mut other = SsStm::scratch::<0, 1>();
        let mut writer = SsStm::begin(&store, &mut other).unwrap();
        writer.write(0, 2).unwrap();
        writer.commit().unwrap();
        assert_eq!(tx.read(0), Err(Fault::Conflict(ReadConflict)));
        tx.abort();

        let mut retry = SsStm::begin(&store, &mut scratch).unwrap();
        retry.prefetch_reads(hints);
        assert_eq!(retry.read(0), Ok(2));
        assert_eq!(retry.read(0), Ok(2));
        retry.commit().unwrap();
        assert_eq!(versions(&store), [2]);
        assert_eq!(SsStm::into_values(store), [2]);
    }
}

#[test]
fn out_of_order_read_advances_the_snapshot_and_discards_stale_hints() {
    let store = SsStm::init([60, 40]);
    let mut scratch = SsStm::scratch::<2, 0>();
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 1]);
    replace_pair(&store);
    assert_eq!(tx.read(1), Ok(70));
    assert_eq!(tx.read(0), Ok(30));
    tx.commit().unwrap();
    assert_eq!(versions(&store), [2, 2]);
}

#[test]
fn unused_locked_hints_and_duplicates_do_not_consume_capacity() {
    let store = SsStm::init([1, 2, 3]);
    let mut holder = SsStm::scratch::<0, 1>();
    let mut lock = SsStm::begin(&store, &mut holder).unwrap();
    lock.write(2, 30).unwrap();
    lock.prepare().unwrap();

    let mut scratch = SsStm::scratch::<2, 1>();
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[usize::MAX, 2, 0]);
    assert_eq!(tx.read(0), Ok(1));
    tx.commit().unwrap();

    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 0, 1, 2]);
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read(1), Ok(2));
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read(2), Err(Fault::ReadFull));
    tx.abort();

    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[2]);
    assert_eq!(tx.read(2), Err(Fault::Conflict(ReadConflict)));
    tx.abort();
    drop(lock);
    assert_eq!(versions(&store), [0, 0, 0]);
    assert_eq!(SsStm::into_values(store), [1, 2, 3]);
}

#[test]
fn pending_and_duplicate_hints_leave_room_for_unplanned_reads() {
    let store = SsStm::init([10, 11, 12, 13, 14, 15]);
    let mut scratch = SsStm::scratch::<4, 2>();
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[2, 0, 0, 1]);
    tx.write(2, 22).unwrap();
    assert_eq!(tx.read(2), Ok(22));
    assert_eq!(tx.read(0), Ok(10));
    assert_eq!(tx.read(0), Ok(10));
    assert_eq!(tx.read(1), Ok(11));
    assert_eq!(tx.read(3), Ok(13));
    assert_eq!(tx.read(4), Ok(14));
    assert_eq!(tx.read(1), Ok(11));
    assert_eq!(tx.read(5), Err(Fault::ReadFull));
    tx.abort();
    assert_eq!(versions(&store), [0; 6]);

    let mut retry = SsStm::begin(&store, &mut scratch).unwrap();
    retry.prefetch_reads(&[0, 1, 2, 3]);
    assert_eq!(retry.read(0), Ok(10));
    // The unexpected read must replace the unused hint for slot 1.
    assert_eq!(retry.read(4), Ok(14));
    let mut other = SsStm::scratch::<0, 1>();
    let mut writer = SsStm::begin(&store, &mut other).unwrap();
    writer.write(1, 21).unwrap();
    writer.commit().unwrap();
    retry.write(0, 20).unwrap();
    retry.write(4, 24).unwrap();
    retry.commit().unwrap();
    assert_eq!(versions(&store), [2, 2, 0, 0, 2, 0]);
    assert_eq!(SsStm::into_values(store), [20, 21, 12, 13, 24, 15]);
}

#[test]
fn colliding_slots_keep_distinct_versions_and_reordered_writes_stay_unique() {
    let store = SsStm::init([1; 129]);
    store.cells[64].version.store(4, SeqCst);
    store.cells[128].version.store(8, SeqCst);
    let mut scratch = SsStm::scratch::<3, 3>();
    for conflict in [true, false] {
        let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
        tx.prefetch_reads(&[0, 64, 128]);
        assert_eq!(tx.read(0), Ok(1));
        assert_eq!(tx.read(64), Ok(1));
        assert_eq!(tx.read(128), Ok(if conflict { 1 } else { 2 }));
        assert_eq!(tx.read(64), Ok(1));
        tx.write(64, 3).unwrap();
        // The next write index now points at the already buffered slot.
        tx.write(64, 4).unwrap();
        tx.write(128, 5).unwrap();
        tx.write(0, 6).unwrap();
        tx.write(64, 7).unwrap();
        assert_eq!(tx.read(64), Ok(7));
        if conflict {
            let mut other = SsStm::scratch::<0, 1>();
            let mut writer = SsStm::begin(&store, &mut other).unwrap();
            writer.write(128, 2).unwrap();
            writer.commit().unwrap();
            assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
            let restored = versions(&store);
            assert_eq!([restored[0], restored[64], restored[128]], [0, 4, 10]);
        } else {
            tx.commit().unwrap();
        }
    }
    let final_versions = versions(&store);
    assert_eq!(
        [final_versions[0], final_versions[64], final_versions[128]],
        [2, 6, 12]
    );
    let values = SsStm::into_values(store);
    assert_eq!([values[0], values[64], values[128]], [6, 7, 5]);
}

#[test]
fn extending_after_writes_rechecks_every_overlap_including_compacted_reads() {
    let store = SsStm::init([1, 2, 3]);
    let mut scratch = SsStm::scratch::<3, 2>();
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 0, 1]);
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read(1), Ok(2));
    tx.write(0, 10).unwrap();
    tx.write(1, 20).unwrap();
    let mut other = SsStm::scratch::<0, 2>();
    let mut writer = SsStm::begin(&store, &mut other).unwrap();
    writer.write(1, 21).unwrap();
    writer.write(2, 31).unwrap();
    writer.commit().unwrap();
    assert_eq!(tx.read(2), Err(Fault::Conflict(ReadConflict)));
    tx.abort();
    let mut retry = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(retry.read(1), Ok(21));
    retry.write(1, 22).unwrap();
    assert_eq!(retry.read(2), Ok(31));
    retry.commit().unwrap();
    assert_eq!(versions(&store), [0, 4, 2]);
    assert_eq!(SsStm::into_values(store), [1, 22, 31]);
}

#[test]
fn invalid_write_precedes_capacity_check_and_abort_preserves_store() {
    fn check<P: Backoff>() {
        type B<P> = Bounded<Native, P>;
        let mut scratch = B::<P>::scratch::<1, 2>();
        let empty = B::<P>::init([]);
        let mut tx = B::<P>::begin(&empty, &mut scratch).unwrap();
        assert_eq!(tx.write(0, 99), Err(Fault::OutOfBounds));
        tx.abort();
        assert_eq!(B::<P>::last_conflict_slot(&scratch), None);

        let store = B::<P>::init([10, 20, 30]);
        for (pending, slot, fault) in [
            (1, 3, Fault::OutOfBounds),
            (1, usize::MAX, Fault::OutOfBounds),
            (2, 3, Fault::OutOfBounds),
            (2, usize::MAX, Fault::OutOfBounds),
            (2, 2, Fault::WriteFull),
        ] {
            let mut tx = B::<P>::begin(&store, &mut scratch).unwrap();
            for i in 0..pending {
                tx.write(i, 88).unwrap();
            }
            assert_eq!(tx.write(slot, 99), Err(fault));
            assert_eq!(tx.write_count(), pending);
            tx.abort();
            assert_eq!(B::<P>::last_conflict_slot(&scratch), None);
            assert_eq!(versions(&store), [0, 0, 0]);
            let values = store.cells.each_ref().map(|c| c.value.load(SeqCst));
            assert_eq!(values, [10, 20, 30]);
        }
        let mut retry = B::<P>::begin(&store, &mut scratch).unwrap();
        assert_eq!(retry.write_count(), 0);
        assert_eq!(retry.read(0), Ok(10));
        retry.write(1, 21).unwrap();
        retry.write(2, 31).unwrap();
        retry.commit().unwrap();
        assert_eq!(versions(&store), [0, 2, 2]);
        assert_eq!(B::<P>::into_values(store), [10, 21, 31]);
    }
    check::<History>();
    check::<()>();
}

#[test]
fn single_write_exhaustion_releases_the_lock_and_preserves_the_last_commit() {
    let store = SsStm::init([1, 2]);
    store.cells[0].version.store(Version::MAX - 3, SeqCst);
    let mut scratch = SsStm::scratch::<1, 2>();
    let mut last = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(last.read(0), Ok(1));
    last.write(0, 3).unwrap();
    last.commit().unwrap();
    for blind in [true, false] {
        let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
        if !blind {
            assert_eq!(tx.read(0), Ok(3));
        }
        tx.write(0, 4).unwrap();
        assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        assert_eq!(versions(&store), [Version::MAX - 1, 0]);
    }
    let mut reuse = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(reuse.read(0), Ok(3));
    reuse.write(1, 5).unwrap();
    reuse.commit().unwrap();
    assert_eq!(versions(&store), [Version::MAX - 1, 2]);
    assert_eq!(SsStm::into_values(store), [3, 5]);
}

#[test]
fn exhaustion_restores_every_version_and_exclusive_rebase_preserves_values() {
    fn check<P: Backoff>() {
        type B<P> = Bounded<Native, P>;
        let mut store = B::<P>::init([1, 2]);
        store.cells[1].version.store(Version::MAX - 3, SeqCst);
        replace_pair(&store);
        let mut scratch = B::<P>::scratch::<1, 2>();
        let mut tx = B::<P>::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(1), Ok(70));
        tx.write(0, 90).unwrap();
        tx.write(1, 10).unwrap();
        assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        assert_eq!(versions(&store), [2, Version::MAX - 1]);
        let mut tx = B::<P>::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(1), Ok(70));
        tx.commit().unwrap();
        store.cells[1].version.store(Version::MAX, SeqCst);
        assert_eq!(B::<P>::rebase(&mut store), Err(RebaseError::Locked));
        assert_eq!(versions(&store), [2, Version::MAX]);
        store.cells[1].version.store(Version::MAX - 1, SeqCst);
        B::<P>::rebase(&mut store).unwrap();
        assert_eq!(versions(&store), [0, 0]);
        let mut tx = B::<P>::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(1), Ok(70));
        tx.write(1, 71).unwrap();
        tx.commit().unwrap();
        assert_eq!(B::<P>::into_values(store), [30, 71]);
    }
    check::<History>();
    check::<()>();
}

#[test]
fn hint_reports_the_failed_observation_even_on_snapshot_extension() {
    type B = SsStm;
    let store = B::init([10, 20, 30]);
    let mut scratch = B::scratch::<3, 1>();
    let mut other = B::scratch::<0, 1>();
    assert_eq!(B::last_conflict_slot(&scratch), None);
    for (extend, slot) in [(false, 0), (true, 2)] {
        let mut tx = B::begin(&store, &mut scratch).unwrap();
        tx.prefetch_reads(&[1, slot]);
        assert_eq!(tx.read(1), Ok(20));
        if extend {
            assert_eq!(tx.read(slot), Ok(30));
        }
        tx.write(1, 99).unwrap();
        let mut writer = B::begin(&store, &mut other).unwrap();
        writer.write(slot, 42).unwrap();
        writer.commit().unwrap();

        // On extension, reading slot 0 detects an invalidated read of slot 2.
        assert_eq!(tx.read(0), Err(Fault::Conflict(ReadConflict)));
        tx.abort();
        assert_eq!(B::last_conflict_slot(&scratch), Some(slot));
        assert_eq!(B::last_conflict_slot(&other), None);
    }
    let mut next = B::begin(&store, &mut scratch).unwrap();
    assert_eq!(next.read(3), Err(Fault::OutOfBounds));
    next.abort();
    assert_eq!(B::last_conflict_slot(&scratch), None);
    assert_eq!(versions(&store), [2, 0, 2]);
    assert_eq!(B::into_values(store), [42, 20, 42]);
}

#[test]
fn hint_reports_failed_cas_or_validation_and_restores_locks() {
    fn check<P: Backoff>() {
        type B<P> = Bounded<Native, P>;

        for reason in [WriteLock, Validation] {
            let store = B::<P>::init([10, 20, 30]);
            let mut scratch = B::<P>::scratch::<2, 2>();
            let mut tx = B::<P>::begin(&store, &mut scratch).unwrap();
            assert_eq!(tx.read(1), Ok(20));
            assert_eq!(tx.read(2), Ok(30));
            if reason == WriteLock {
                tx.write(2, 99).unwrap();
            }
            tx.write(0, 88).unwrap();
            let mut other = B::<P>::scratch::<0, 1>();
            let mut writer = B::<P>::begin(&store, &mut other).unwrap();
            writer.write(2, 42).unwrap();
            writer.commit().unwrap();

            let result = tx.commit();
            assert_eq!(result, Err(Fault::Conflict(reason)));
            B::<P>::record_attempt(&mut scratch, AttemptOutcome::Conflict(reason));
            assert_eq!(B::<P>::last_conflict_slot(&scratch), Some(2));
            assert_eq!(versions(&store), [0, 0, 2]);
            let mut retry = B::<P>::begin(&store, &mut scratch).unwrap();
            assert_eq!(retry.read(0), Ok(10));
            assert_eq!(retry.read(2), Ok(42));
            retry.write(0, 11).unwrap();
            retry.commit().unwrap();
            assert_eq!(B::<P>::last_conflict_slot(&scratch), None);
            assert_eq!(B::<P>::into_values(store), [11, 20, 42]);
        }
    }
    check::<History>();
    check::<()>();
}

#[test]
fn retry_thresholds_are_worker_local_bounded_and_use_the_updated_score() {
    use AttemptOutcome::*;
    use ConflictReason::{Begin, ClockReservation};
    let mut cx = SsStm::scratch::<0, 0>();
    let peer = SsStm::scratch::<0, 0>();
    for n in 1..=64 {
        SsStm::record_attempt(&mut cx, Conflict(Validation));
        SsStm::record_attempt(&mut cx, Aborted);
        assert_eq!(cx.history.0, n.min(31));
        assert_eq!(peer.history.0, 0);
        for reason in [ReadConflict, WriteLock, Validation, Begin, ClockReservation] {
            let waiting = match reason {
                ReadConflict => n >= 16,
                WriteLock | Validation => n >= 2,
                _ => false,
            };
            for (count, spins) in [
                (0, 0),
                (1, 4),
                (2, 8),
                (3, 16),
                (4, 32),
                (5, 64),
                (u32::MAX, 64),
            ] {
                assert_eq!(
                    cx.history.spins(reason, count),
                    if waiting { spins } else { 0 }
                );
            }
        }
    }
    for i in 1..=17 {
        SsStm::record_attempt(&mut cx, Committed);
        assert_eq!(cx.history.0, 31u8.saturating_sub(2 * i));
    }
    if Version::BITS == 64 {
        assert_eq!(SsStm::ID, "ss-stm-64");
        assert_eq!(SsStmBase::ID, "ss-stm-base-64");
    } else {
        assert_eq!(SsStm::ID, "ss-stm");
        assert_eq!(SsStmBase::ID, "ss-stm-base");
    }
    const {
        assert!(!SsStmBase::RETRY_BACKOFF);
    }
}

#[test]
fn restored_branch_retains_read_for_validation_and_wait_dependencies() {
    fn check<P: Backoff>() {
        type B<P> = Bounded<Native, P>;
        let store = B::<P>::init([10, 20, 30]);
        let mut cx = B::<P>::scratch::<2, 2>();
        let mut tx = B::<P>::begin(&store, &mut cx).unwrap();
        tx.prefetch_reads(&[1, 2]);
        assert_eq!(tx.read_count(), 0);
        tx.write(0, 11).unwrap();
        let mut saved = [0];
        assert_eq!(tx.save_writes(&mut saved), Some(1));
        assert_eq!(tx.read(1), Ok(20));
        tx.write(1, 21).unwrap();
        tx.write(0, 12).unwrap();
        assert_eq!(tx.save_writes(&mut saved), None);
        assert_eq!(saved, [11]);
        assert!(!tx.restore_writes(&[1, 2, 3]));
        assert_eq!(tx.read(0), Ok(12));
        assert!(tx.restore_writes(&saved));
        assert_eq!(tx.read(0), Ok(11));
        assert_eq!((tx.read_count(), tx.write_count()), (1, 1));
        assert_eq!(tx.access().unwrap().read_slot(0), Some(1));
        assert_eq!(tx.access().unwrap().read_slot(1), None);
        assert_eq!(tx.access().unwrap().write_slot(1), None);
        tx.write(2, 31).unwrap();
        let mut peer = B::<P>::scratch::<0, 1>();
        let mut writer = B::<P>::begin(&store, &mut peer).unwrap();
        writer.write(1, 22).unwrap();
        writer.commit().unwrap();
        assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
        assert_eq!(B::<P>::last_conflict_slot(&cx), Some(1));
        assert_eq!(versions(&store), [0, 2, 0]);
        let mut next = B::<P>::begin(&store, &mut cx).unwrap();
        assert_eq!(next.read(0), Ok(10));
        next.write(0, 13).unwrap();
        next.commit().unwrap();
        assert_eq!(B::<P>::last_conflict_slot(&cx), None);
        assert_eq!(B::<P>::into_values(store), [13, 22, 30]);
    }
    check::<History>();
    check::<()>();
}

#[test]
fn crossing_the_low_half_preserves_upper_bits_for_every_check_and_rollback() {
    const HIGH: Version = 1 << (Version::BITS / 2);
    fn check<P: Backoff>() {
        type B<P> = Bounded<Native, P>;
        let mut store = B::<P>::init([10, 20]);
        store.cells[0].version.store(HIGH - 2, SeqCst);
        let mut cx = B::<P>::scratch::<2, 2>();
        let mut first = B::<P>::begin(&store, &mut cx).unwrap();
        assert_eq!(first.read(0), Ok(10));
        first.write(0, 11).unwrap();
        first.commit().unwrap();
        assert_eq!(versions(&store), [HIGH, 0]);
        for reason in [ReadConflict, WriteLock, Validation] {
            let mut tx = B::<P>::begin(&store, &mut cx).unwrap();
            tx.prefetch_reads(&[0, 1]);
            assert_eq!(tx.read(0), Ok(11));
            if reason != ReadConflict {
                assert_eq!(tx.read(1), Ok(20));
            }
            tx.write(0, 99).unwrap();
            if reason == WriteLock {
                tx.write(1, 88).unwrap();
            }

            // Simulate many same-value updates to slot 1, changing only
            // the upper half of its version while this attempt is live.
            store.cells[1].version.fetch_add(HIGH, SeqCst);
            if reason == ReadConflict {
                assert_eq!(tx.read(1), Err(Fault::Conflict(reason)));
                tx.abort();
            } else {
                assert_eq!(tx.commit(), Err(Fault::Conflict(reason)));
            }
            assert_eq!(B::<P>::last_conflict_slot(&cx), Some(1));
            assert_eq!(versions(&store)[0], HIGH);
        }
        assert_eq!(versions(&store), [HIGH, 3 * HIGH]);
        let mut reuse = B::<P>::begin(&store, &mut cx).unwrap();
        assert_eq!(reuse.read(0), Ok(11));
        assert_eq!(reuse.read(1), Ok(20));
        reuse.write(1, 21).unwrap();
        reuse.commit().unwrap();
        assert_eq!(versions(&store), [HIGH, 3 * HIGH + 2]);
        B::<P>::rebase(&mut store).unwrap();
        assert_eq!(versions(&store), [0, 0]);
        assert_eq!(B::<P>::into_values(store), [11, 21]);
    }
    check::<History>();
    check::<()>();
}

#[test]
fn segment_exhaustion_restores_prefix_and_other_segments_until_rebase() {
    use crate::segmented_tests::{Limit, Table, maintain};
    type B = Bounded<Limit<2>, History>;
    let mut store = B::init([10]);
    let mut cells = [[20, 30], [40, 50]].map(|v| v.map(B::init_cell));
    let mut scratch = B::scratch::<2, 3>();
    let mut tx = B::begin_with_segments(&store, &mut scratch, Table(&cells)).unwrap();
    tx.write(4, 51).unwrap();
    tx.commit().unwrap();

    let mut tx = B::begin_with_segments(&store, &mut scratch, Table(&cells)).unwrap();
    assert_eq!(tx.read(4), Ok(51));
    assert_eq!(tx.read(0), Ok(10));
    for slot in [4, 2, 0] {
        tx.write(slot, 88).unwrap();
    }
    assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
    assert_eq!(versions(&store), [0]);
    assert_eq!(cells[0][1].version.load(SeqCst), 0);
    assert_eq!(cells[1][1].version.load(SeqCst), 2);
    assert_eq!(
        B::check_segment(&cells[1], true),
        Err(RebaseError::Mismatch)
    );
    version::reset(&cells[0][0].version, LOCKED);
    assert_eq!(
        maintain::<B, 1>(&mut store, &mut cells, &[]),
        Err(RebaseError::Locked)
    );
    assert_eq!(cells[1][1].version.load(SeqCst), 2);
    version::reset(&cells[0][0].version, 0);
    maintain::<B, 1>(&mut store, &mut cells, &[]).unwrap();
    let mut tx = B::begin_with_segments(&store, &mut scratch, Table(&cells)).unwrap();
    assert_eq!(tx.read(4), Ok(51));
    assert_eq!(tx.read(2), Ok(30));
    tx.write(4, 52).unwrap();
    tx.commit().unwrap();
    assert_eq!(B::into_values(store), [10]);
    assert_eq!(cells.map(|s| s.map(B::into_value)), [[20, 30], [40, 52]]);
}

#[test]
fn segment_validation_detects_stale_overlap_and_tracks_costs() {
    use crate::segmented_tests::Table;
    type B = SsStmWithCounters;
    let store = B::init([0]);
    let cells = [[1, 2].map(B::init_cell)];
    let mut cx = B::scratch::<1, 2>();
    for (i, reason) in [Validation, WriteLock, ReadConflict]
        .into_iter()
        .enumerate()
    {
        let mut tx = B::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
        assert_eq!(tx.read(2), Ok(i as u32 + 2));
        tx.write(0, 7).unwrap();
        if reason == WriteLock {
            tx.write(2, 8).unwrap();
        }
        let mut other = B::scratch::<0, 1>();
        let mut writer = B::begin_with_segments(&store, &mut other, Table(&cells)).unwrap();
        writer.write(2, i as u32 + 3).unwrap();
        writer.commit().unwrap();
        if reason == ReadConflict {
            assert_eq!(tx.read(2), Err(Fault::Conflict(reason)));
            tx.abort();
        } else {
            assert_eq!(tx.commit(), Err(Fault::Conflict(reason)));
        }
        assert_eq!(B::last_conflict_slot(&cx), Some(2));
        assert_eq!(versions(&store), [0]);
        let counts = B::take_counters(&mut cx).unwrap();
        assert_eq!(counts.cas_attempts, Some([1, 2, 0][i]));
        let skipped = u64::from(crate::SS_REREAD && reason == ReadConflict);
        assert_eq!(counts.validations, Some([2, 1, 2][i] - skipped));
        assert_eq!(counts.scanned_entries, Some([1, 2, 3][i] - skipped));
        assert_eq!(B::take_counters(&mut cx).unwrap().cas_attempts, Some(0));
    }
    assert_eq!(B::into_values(store), [0]);
    assert_eq!(cells.map(|s| s.map(B::into_value)), [[1, 5]]);
}

#[derive(Clone, Copy)]
enum ReadPath {
    Ordinary,
    Revisit,
    Position(usize),
    Paired(usize),
}

impl ReadPath {
    const CASES: [Self; 8] = [
        Self::Ordinary,
        Self::Revisit,
        Self::Position(0),
        Self::Position(1),
        Self::Position(usize::MAX),
        Self::Paired(0),
        Self::Paired(1),
        Self::Paired(usize::MAX),
    ];

    fn read(self, tx: &mut impl Attempt, slot: usize) -> Result<u32, Fault> {
        match self {
            Self::Ordinary => tx.read(slot),
            Self::Revisit => tx.read_revisit(slot),
            Self::Position(mut cursor) => tx.read_revisit_next(slot, &mut cursor),
            Self::Paired(mut cursor) => {
                let mut last = 0;
                let result = tx.read_revisit_at(slot, &mut cursor, &mut last);
                if result.is_err() || !crate::SS_ORDERED {
                    assert_eq!(last, usize::MAX);
                }
                result
            }
        }
    }

    fn reuses_first(self) -> bool {
        crate::SS_REREAD
            || (crate::SS_SELECTIVE && !matches!(self, Self::Ordinary))
            || (crate::SS_POSITION && matches!(self, Self::Position(0) | Self::Paired(0)))
    }
}

#[test]
fn revisit_requires_an_exact_active_slot_even_when_the_mask_collides() {
    type B = SsStmWithCounters;
    let db = B::init([1; 129]);
    db.cells[64].version.store(4, SeqCst);
    let mut scratch = B::scratch::<2, 1>();
    for (slot, fault) in [(128, Fault::ReadFull), (usize::MAX, Fault::OutOfBounds)] {
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(1));
        // Slots 0, 64 and 128 share a bit but have independent versions.
        assert_eq!(tx.read_revisit(64), Ok(1));
        assert_eq!(tx.read_slot(1), Some(64));
        assert_eq!(tx.read_revisit(64), Ok(1));
        tx.write(1, 9).unwrap();
        assert_eq!(tx.read_revisit(1), Ok(9));
        assert_eq!(tx.read_revisit(slot), Err(fault));
        assert_eq!(tx.read_count(), 2);
        tx.abort();
        assert_eq!(B::last_conflict_slot(&scratch), None);
        let d = B::scan_details(&scratch).unwrap();
        assert_eq!(
            d.rereads,
            u64::from(crate::SS_REREAD || crate::SS_SELECTIVE)
        );
        assert_eq!(d.revalidate.calls, 3 - d.rereads);
        assert_eq!(
            B::take_counters(&mut scratch).unwrap().cas_attempts,
            Some(0)
        );
    }
    let mut next = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(next.read_revisit(1), Ok(1));
    assert_eq!(next.read_revisit(128), Ok(1));
    next.write(128, 7).unwrap();
    next.commit().unwrap();
    let mut expected = [1; 129];
    expected[128] = 7;
    assert_eq!(B::into_values(db), expected);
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
    use crate::segmented_tests::Table;
    type B = SsStmWithCounters;
    let db = B::init([1]);
    let cells = [[2, 3].map(B::init_cell)];
    let mut scratch = B::scratch::<2, 15>();
    let mut tx = B::begin_with_segments(&db, &mut scratch, Table(&cells)).unwrap();
    assert_eq!(tx.read(1), Ok(2));
    tx.write(0, 4).unwrap();
    let (mut cursor, mut last) = (0, usize::MAX);
    assert_eq!(tx.read_revisit_at(2, &mut cursor, &mut last), Ok(3));
    assert_eq!((cursor, last), (1, 1));
    tx.write_revisit(2, 5, last).unwrap();
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.pending.entries, d.link.entries), (2, 1));
    assert_eq!(B::into_values(db), [4]);
    assert_eq!(cells.map(|s| s.map(B::into_value)), [[2, 5]]);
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

#[cfg(feature = "ss-position")]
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
    assert_eq!(
        (d.position_hits, d.slot_hints, d.slot_collisions),
        (1, 0, 2)
    );
    // Initial collision, hit, three duplicates, then a failed new read.
    assert_eq!(d.slot.entries, 2 + 1 + 3 + 4 + 3 + 4);
    assert_eq!(
        d.rereads,
        if crate::SS_REREAD || crate::SS_SELECTIVE {
            4
        } else {
            1
        }
    );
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

#[cfg(feature = "ss-position")]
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

#[test]
fn rereading_x_can_keep_the_old_snapshot_but_must_not_extend_it_past_y() {
    fn check(action: u8, path: ReadPath) {
        type B = SsStmWithCounters;
        let db = B::init([1, 2, 3]);
        let mut scratch = B::scratch::<3, 1>();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(1));
        assert_eq!(tx.read(1), Ok(2));

        let mut other = B::scratch::<0, 1>();
        let mut writer = B::begin(&db, &mut other).unwrap();
        writer.write(1, 22).unwrap();
        writer.commit().unwrap();

        let reuse = path.reuses_first();
        let x = path.read(&mut tx, 0);
        if !reuse {
            assert_eq!(x, Err(Fault::Conflict(ReadConflict)));
            tx.abort();
        } else {
            assert_eq!(x, Ok(1));
            match action {
                0 => tx.commit().unwrap(),
                1 => {
                    // Even a marked read must validate when the slot is new.
                    assert_eq!(path.read(&mut tx, 2), Err(Fault::Conflict(ReadConflict)));
                    tx.abort();
                }
                _ => {
                    tx.write(0, 11).unwrap();
                    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
                }
            }
        }
        assert_eq!(versions(&db), [0, 2, 0]);
        let success = reuse && action == 0;
        assert_eq!(B::last_conflict_slot(&scratch), (!success).then_some(1));
        let details = B::scan_details(&scratch).unwrap();
        assert_eq!(details.rereads, u64::from(reuse));
        assert_eq!(
            B::take_counters(&mut scratch).unwrap().scanned_entries,
            Some(details.scanned_entries())
        );
        let mut next = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(next.read(1), Ok(22));
        next.commit().unwrap();
        assert_eq!(B::into_values(db), [1, 22, 3]);
    }
    for action in 0..3 {
        for path in ReadPath::CASES {
            check(action, path);
        }
    }
}

#[test]
fn a_reread_rejects_a_lock_and_an_unchanged_value_at_a_new_version() {
    fn check(publish: bool, path: ReadPath) {
        let store = SsStm::init([7]);
        let mut scratch = SsStm::scratch::<1, 0>();
        let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(7));
        let mut other = SsStm::scratch::<0, 1>();
        let mut writer = SsStm::begin(&store, &mut other).unwrap();
        writer.write(0, 7).unwrap();
        if publish {
            writer.commit().unwrap();
            assert_eq!(path.read(&mut tx, 0), Err(Fault::Conflict(ReadConflict)));
        } else {
            writer.prepare().unwrap();
            assert_eq!(path.read(&mut tx, 0), Err(Fault::Conflict(ReadConflict)));
            writer.abort();
        }
        tx.abort();
        assert_eq!(SsStm::last_conflict_slot(&scratch), Some(0));
        assert_eq!(versions(&store), [if publish { 2 } else { 0 }]);
        let mut next = SsStm::begin(&store, &mut scratch).unwrap();
        assert_eq!(next.read(0), Ok(7));
        next.commit().unwrap();
        assert_eq!(SsStm::into_values(store), [7]);
    }
    for publish in [false, true] {
        for path in ReadPath::CASES {
            check(publish, path);
        }
    }
}

#[test]
fn mismatched_prefetch_on_reread_discards_the_tail_and_keeps_pending_priority() {
    for path in ReadPath::CASES {
        check_prefetch_on_reread(path);
    }
}

fn check_prefetch_on_reread(path: ReadPath) {
    type B = SsStmWithCounters;
    let db = B::init([1, 2]);
    let mut scratch = B::scratch::<3, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 0, 1]);
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(path.read(&mut tx, 0), Ok(1));
    let mut other = B::scratch::<0, 1>();
    let mut writer = B::begin(&db, &mut other).unwrap();
    writer.write(1, 3).unwrap();
    writer.commit().unwrap();
    assert_eq!(path.read(&mut tx, 0), Ok(1));
    assert_eq!(tx.read(1), Ok(3));
    tx.write(0, 4).unwrap();
    assert_eq!(path.read(&mut tx, 0), Ok(4));
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.slot_hits, d.slot_first, d.slot.calls), (2, 2, 4));
    assert_eq!(d.rereads, u64::from(path.reuses_first()));
    assert_eq!(d.revalidate.calls, 2 - d.rereads);
    assert_eq!((d.finalize.calls, d.finalize.entries), (1, 2));
    assert_eq!((d.pending.calls, d.pending.entries), (6, 1));
    assert_eq!((d.link.calls, d.link.entries), (1, 1));
    let counts = B::take_counters(&mut scratch).unwrap();
    assert_eq!(counts.cas_attempts, Some(1));
    assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
    assert_eq!(B::into_values(db), [4, 3]);
}

#[test]
fn failed_attempt_and_retry_share_totals_until_the_request_resets_them() {
    type B = SsStmWithCounters;
    let db = B::init([1; 65]);
    let mut scratch = B::scratch::<2, 1>();
    let mut other = B::scratch::<0, 1>();
    for attempt in 0..2 {
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(1));
        assert_eq!(tx.read(64), Ok(1 + attempt));
        tx.write(0, 3).unwrap();
        if attempt == 0 {
            let mut writer = B::begin(&db, &mut other).unwrap();
            writer.write(64, 2).unwrap();
            writer.commit().unwrap();
            assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
            assert_eq!(versions(&db)[0], 0);
            assert_eq!(B::scan_details(&scratch).unwrap().slot.calls, 2);
        } else {
            tx.commit().unwrap();
        }
    }
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.slot.calls, d.slot.entries, d.slot_collisions), (4, 2, 2));
    assert_eq!((d.link.calls, d.link.entries), (2, 2));
    assert_eq!((d.revalidate.calls, d.revalidate.entries), (4, 2));
    assert_eq!((d.finalize.calls, d.finalize.entries), (2, 4));
    let totals = B::take_counters(&mut scratch).unwrap();
    assert_eq!(totals.scanned_entries, Some(10));
    assert_eq!(totals.scanned_entries, Some(d.scanned_entries()));
    assert_eq!(totals.validations, Some(6));
    assert_eq!(totals.cas_attempts, Some(2));
    assert_eq!(B::scan_details(&scratch), Some(Default::default()));
    assert_eq!(SsStm::scan_details(&SsStm::scratch::<2, 1>()), None);
    let values = B::into_values(db);
    assert_eq!((values[0], values[64]), (3, 2));
}
