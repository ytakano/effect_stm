use super::*;
use crate::atomic::Step;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use stm_spi::ConflictReason::{Read as ReadConflict, Validation, WriteLock};

fn versions<const N: usize>(store: &Store<N>) -> [u32; N] {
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
    use Step::*;
    struct Trace;
    static INDEX: AtomicUsize = AtomicUsize::new(0);
    static MISMATCH: AtomicBool = AtomicBool::new(false);
    const EXPECTED: &[Step] = &[
        Load(0),
        Load(4),
        Candidate(0, 60),
        Load(0),
        Candidate(1, 40),
        Load(4),
        Cas(Ok(0)),
        Cas(Ok(4)),
        Store(30),
        Store(70),
        Store(2),
        Store(6),
    ];
    impl Observer for Trace {
        fn step(step: Step) {
            if EXPECTED.get(INDEX.fetch_add(1, SeqCst)) != Some(&step) {
                MISMATCH.store(true, SeqCst);
            }
        }
    }
    let store = SsStm::init([60, 40]);
    store.cells[1].version.store(4, SeqCst);
    let mut scratch = SsStm::scratch::<2, 2>();
    let mut tx = Bounded::<Trace>::begin(&store, &mut scratch).unwrap();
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
fn deferred_read_admits_a_new_target_only_if_the_prefix_still_matches() {
    for change_prefix in [false, true] {
        let store = SsStmLate::init([60, 40]);
        let mut scratch = SsStmLate::scratch::<2, 1>();
        let mut tx = SsStmLate::begin(&store, &mut scratch).unwrap();
        tx.prefetch_reads(&[0, 1]);
        assert_eq!(tx.read(0), Ok(60));
        let mut other = SsStmLate::scratch::<0, 2>();
        let mut writer = SsStmLate::begin(&store, &mut other).unwrap();
        if change_prefix {
            writer.write(0, 30).unwrap();
        }
        writer.write(1, 70).unwrap();
        writer.commit().unwrap();

        if change_prefix {
            assert_eq!(tx.read(1), Err(Fault::Conflict(ReadConflict)));
            tx.abort();
            assert_eq!(versions(&store), [2, 2]);
            let mut retry = SsStmLate::begin(&store, &mut scratch).unwrap();
            retry.prefetch_reads(&[0, 1]);
            assert_eq!(retry.read(0), Ok(30));
            assert_eq!(retry.read(1), Ok(70));
            retry.commit().unwrap();
            assert_eq!(SsStmLate::into_values(store), [30, 70]);
        } else {
            assert_eq!(tx.read(1), Ok(70));
            tx.write(1, 71).unwrap();
            tx.commit().unwrap();
            assert_eq!(SsStmLate::into_values(store), [60, 71]);
        }
    }
}

#[test]
fn deferred_alias_cannot_replace_the_original_observation_in_a_full_log() {
    let store = SsStmLate::init([40]);
    let mut scratch = SsStmLate::scratch::<1, 1>();
    let mut tx = SsStmLate::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 0]);
    assert_eq!(tx.read(0), Ok(40));
    let mut other = SsStmLate::scratch::<0, 1>();
    let mut writer = SsStmLate::begin(&store, &mut other).unwrap();
    writer.write(0, 41).unwrap();
    writer.commit().unwrap();
    assert_eq!(tx.read(0), Err(Fault::Conflict(ReadConflict)));
    tx.abort();
    let mut retry = SsStmLate::begin(&store, &mut scratch).unwrap();
    retry.prefetch_reads(&[0, 0]);
    assert_eq!(retry.read(0), Ok(41));
    assert_eq!(retry.read(0), Ok(41));
    retry.write(0, 42).unwrap();
    retry.commit().unwrap();
    assert_eq!(SsStmLate::into_values(store), [42]);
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
fn empty_store_and_zero_capacity_keep_fault_precedence_and_last_write() {
    assert!(size_of::<Store<0>>() > 0);
    let empty = SsStm::init([]);
    let mut zero = SsStm::scratch::<0, 0>();
    let mut tx = SsStm::begin(&empty, &mut zero).unwrap();
    tx.prefetch_reads(&[0]);
    assert_eq!(tx.read(0), Err(Fault::OutOfBounds));
    tx.abort();
    let store = SsStm::init([1, 2]);
    let mut tx = SsStm::begin(&store, &mut zero).unwrap();
    assert_eq!(tx.write(usize::MAX, 1), Err(Fault::OutOfBounds));
    tx.abort();
    let mut tx = SsStm::begin(&store, &mut zero).unwrap();
    assert_eq!(tx.write(0, 3), Err(Fault::WriteFull));
    tx.abort();
    let mut tx = SsStm::begin(&store, &mut zero).unwrap();
    assert_eq!(tx.read(0), Err(Fault::ReadFull));
    tx.abort();

    let mut scratch = SsStm::scratch::<0, 1>();
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[0]);
    tx.write(0, 3).unwrap();
    tx.write(0, 4).unwrap();
    assert_eq!(tx.read(0), Ok(4));
    assert_eq!(tx.write(1, 5), Err(Fault::WriteFull));
    tx.abort();
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.write(1, 6).unwrap();
    tx.commit().unwrap();
    assert_eq!(SsStm::into_values(store), [1, 6]);
}

#[test]
fn stale_overlap_restores_the_locked_prefix_and_blind_writes_use_current_version() {
    let store = SsStm::init([60, 40]);
    let mut scratch = SsStm::scratch::<1, 2>();
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[1]);
    assert_eq!(tx.read(1), Ok(40));
    tx.write(1, 45).unwrap();
    tx.write(1, 50).unwrap();
    tx.write(0, 50).unwrap();
    replace_pair(&store);
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(versions(&store), [2, 2]);
    let mut retry = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(retry.read(1), Ok(70));
    retry.write(0, 20).unwrap();
    retry.commit().unwrap();
    assert_eq!(versions(&store), [4, 2]);
    assert_eq!(SsStm::into_values(store), [20, 70]);
}

#[test]
fn single_write_uses_the_observed_version_or_the_latest_for_a_blind_write() {
    let store = SsStm::init([60, 40]);
    let mut scratch = SsStm::scratch::<1, 4>();
    let mut stale = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(stale.read(1), Ok(40));
    stale.write(1, 50).unwrap();
    replace_pair(&store);
    assert_eq!(stale.commit(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(versions(&store), [2, 2]);
    let mut check = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(check.read(1), Ok(70));
    check.commit().unwrap();
    let mut blind = SsStm::begin(&store, &mut scratch).unwrap();
    blind.write(1, 55).unwrap();
    blind.write(1, 60).unwrap();
    assert_eq!(blind.read(1), Ok(60));
    replace_pair(&store);
    blind.commit().unwrap();
    assert_eq!(versions(&store), [4, 6]);
    assert_eq!(SsStm::into_values(store), [30, 60]);
}

#[test]
fn single_write_exhaustion_releases_the_lock_and_preserves_the_last_commit() {
    let store = SsStm::init([1, 2]);
    store.cells[0].version.store(u32::MAX - 3, SeqCst);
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
        assert_eq!(versions(&store), [u32::MAX - 1, 0]);
    }
    let mut reuse = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(reuse.read(0), Ok(3));
    reuse.write(1, 5).unwrap();
    reuse.commit().unwrap();
    assert_eq!(versions(&store), [u32::MAX - 1, 2]);
    assert_eq!(SsStm::into_values(store), [3, 5]);
}

#[test]
fn write_skew_fails_validation_and_releases_the_other_lock() {
    let store = SsStm::init([1, 1]);
    let [mut left, mut right] = [(); 2].map(|_| SsStm::scratch::<2, 1>());
    let mut a = SsStm::begin(&store, &mut left).unwrap();
    let mut b = SsStm::begin(&store, &mut right).unwrap();
    a.prefetch_reads(&[0, 1]);
    for tx in [&mut a, &mut b] {
        assert_eq!(tx.read(0), Ok(1));
        assert_eq!(tx.read(1), Ok(1));
    }
    a.write(0, 0).unwrap();
    b.write(1, 0).unwrap();
    a.commit().unwrap();
    assert_eq!(b.commit(), Err(Fault::Conflict(Validation)));
    assert_eq!(versions(&store), [2, 0]);
    let mut retry = SsStm::begin(&store, &mut right).unwrap();
    assert_eq!(retry.read(1), Ok(1));
    retry.commit().unwrap();
    assert_eq!(SsStm::into_values(store), [0, 1]);
}

#[test]
fn exhaustion_restores_every_version_and_exclusive_rebase_preserves_values() {
    let mut store = SsStm::init([1, 2]);
    store.cells[1].version.store(u32::MAX - 3, SeqCst);
    replace_pair(&store);
    let mut scratch = SsStm::scratch::<1, 2>();
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(70));
    tx.write(0, 90).unwrap();
    tx.write(1, 10).unwrap();
    assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
    assert_eq!(versions(&store), [2, u32::MAX - 1]);
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(70));
    tx.commit().unwrap();
    store.cells[1].version.store(u32::MAX, SeqCst);
    assert_eq!(SsStm::rebase(&mut store), Err(RebaseError::Locked));
    assert_eq!(versions(&store), [2, u32::MAX]);
    store.cells[1].version.store(u32::MAX - 1, SeqCst);
    SsStm::rebase(&mut store).unwrap();
    assert_eq!(versions(&store), [0, 0]);
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(70));
    tx.write(1, 71).unwrap();
    tx.commit().unwrap();
    assert_eq!(SsStm::into_values(store), [30, 71]);
}

#[test]
fn retry_modes_lock_once_and_keep_the_same_snapshot_rules() {
    struct Trace;
    static CAS: AtomicUsize = AtomicUsize::new(0);
    impl Observer for Trace {
        fn step(step: Step) {
            if matches!(step, Step::Cas(_)) {
                CAS.fetch_add(1, SeqCst);
            }
        }
    }

    fn run<P: Policy>(early: bool) {
        let store = SsStm::init([10, 20, 30]);
        store.cells[1].version.store(4, SeqCst);
        let mut scratch = SsStm::scratch::<3, 1>();
        let mut tx = Bounded::<Trace, P>::begin(&store, &mut scratch).unwrap();
        tx.prepare_retry(1, 1).unwrap();
        tx.prepare_retry(0, 1).unwrap();
        assert_eq!(versions(&store), [0, if early { 5 } else { 4 }, 0]);
        assert_eq!(CAS.load(SeqCst), usize::from(early));
        tx.prefetch_reads(&[0, 1, 1]);
        assert_eq!(tx.read(0), Ok(10));
        assert_eq!(tx.read(1), Ok(20));
        assert_eq!(tx.read(1), Ok(20));
        assert_eq!(tx.read(1), Ok(20));
        tx.write(1, 21).unwrap();
        tx.write(1, 22).unwrap();
        assert_eq!(tx.read(1), Ok(22));
        assert_eq!(tx.read(2), Ok(30));
        tx.commit().unwrap();
        assert_eq!(CAS.swap(0, SeqCst), 1);
        assert_eq!(versions(&store), [0, 6, 0]);
        assert_eq!(SsStm::into_values(store), [10, 22, 30]);
    }

    run::<()>(false);
    run::<Retry<false, true>>(false);
    run::<Retry<true, false>>(true);
    run::<Retry<true, true>>(true);
    run::<Growing>(false);
    run::<ByReason<true, false>>(false);
    run::<ByReason<false, true>>(false);
    run::<ByReason<true, true>>(false);
}

#[test]
fn retry_spins_use_the_last_reason_and_total_conflicts_with_a_fixed_cap() {
    use ConflictReason::{Begin, ClockReservation};
    let counts = [0, 1, 2, 3, 4, 5, 6, 7, u32::MAX];
    let waits = [0, 2, 4, 8, 16, 32, 32, 32, 32];
    let none = [0; 9];
    for (reason, read, write, both) in [
        (Begin, none, none, none),
        (ReadConflict, waits, none, waits),
        (WriteLock, none, waits, waits),
        (ClockReservation, none, none, none),
        (Validation, none, waits, waits),
    ] {
        assert_eq!(
            counts.map(|n| ByReason::<true, false>::retry_spins(reason, n)),
            read
        );
        assert_eq!(
            counts.map(|n| ByReason::<false, true>::retry_spins(reason, n)),
            write
        );
        assert_eq!(
            counts.map(|n| ByReason::<true, true>::retry_spins(reason, n)),
            both
        );
        assert_eq!(counts.map(|n| <()>::retry_spins(reason, n)), none);
    }
    assert_eq!(SsStmReadBackoff::ID, "ss-stm-read-backoff");
    assert_eq!(SsStmWriteBackoff::ID, "ss-stm-write-backoff");
    assert_eq!(SsStmBothBackoff::ID, "ss-stm-both-backoff");
}

#[test]
fn double_conflict_reports_the_failed_observation_even_on_snapshot_extension() {
    type B = SsStmDoubleConflict;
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
fn double_conflict_reports_failed_cas_or_validation_and_restores_locks() {
    type B = SsStmDoubleConflict;
    for reason in [WriteLock, Validation] {
        let store = B::init([10, 20, 30]);
        let mut scratch = B::scratch::<2, 2>();
        let mut tx = B::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(1), Ok(20));
        assert_eq!(tx.read(2), Ok(30));
        if reason == WriteLock {
            tx.write(2, 99).unwrap();
        }
        tx.write(0, 88).unwrap();
        let mut other = B::scratch::<0, 1>();
        let mut writer = B::begin(&store, &mut other).unwrap();
        writer.write(2, 42).unwrap();
        writer.commit().unwrap();

        let result = tx.commit();
        assert_eq!(result, Err(Fault::Conflict(reason)));
        B::record_attempt(&mut scratch, result);
        assert_eq!(B::last_conflict_slot(&scratch), Some(2));
        assert_eq!(versions(&store), [0, 0, 2]);
        let mut retry = B::begin(&store, &mut scratch).unwrap();
        assert_eq!(retry.read(0), Ok(10));
        assert_eq!(retry.read(2), Ok(42));
        retry.write(0, 11).unwrap();
        retry.commit().unwrap();
        assert_eq!(B::last_conflict_slot(&scratch), None);
        assert_eq!(B::into_values(store), [11, 20, 42]);
    }
}

#[test]
fn multi_cell_double_restores_both_locks_before_backoff_and_keeps_the_hint() {
    type B = SsStmMultiCellDouble;
    const {
        assert!(B::MULTI_WRITE_BACKOFF);
        assert!(!B::PREPARE_RETRY);
        assert!(!SsStmDoubleConflict::MULTI_WRITE_BACKOFF);
        assert!(!SsStmDouble::MULTI_WRITE_BACKOFF);
    }
    let store = B::init([10, 20, 30]);
    let mut scratch = B::scratch::<1, 2>();
    let mut other = B::scratch::<0, 1>();
    for n in 1..=2 {
        let mut tx = B::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(2), Ok(29 + n));
        tx.write(1, 22).unwrap();
        tx.write(0, 11).unwrap();
        assert_eq!(versions(&store), [0, 0, 2 * (n - 1)]);
        let mut writer = B::begin(&store, &mut other).unwrap();
        writer.write(2, 30 + n).unwrap();
        writer.commit().unwrap();
        let result = tx.commit();
        assert_eq!(result, Err(Fault::Conflict(Validation)));
        assert_eq!(versions(&store), [0, 0, 2 * n]);
        B::record_attempt(&mut scratch, result);
        B::retry_backoff_with_scratch(&scratch, Validation, n);
        assert_eq!(B::last_conflict_slot(&scratch), Some(2));
        assert_eq!(u32::from(scratch.history.score()), n);
    }
    let mut retry = B::begin(&store, &mut scratch).unwrap();
    assert_eq!(retry.read(0), Ok(10));
    retry.write(0, 11).unwrap();
    retry.commit().unwrap();
    B::record_attempt(&mut scratch, Ok(()));
    assert_eq!(scratch.history.score(), 0);
    assert_eq!(B::last_conflict_slot(&scratch), None);
    assert_eq!(B::into_values(store), [11, 20, 32]);
}

#[test]
fn adaptive_thresholds_use_updated_history_and_request_local_counts() {
    use ConflictReason::{Begin, ClockReservation};
    assert_eq!(SsStmAdaptive::ID, "ss-stm-adaptive");
    assert_eq!(SsStmDouble::ID, "ss-stm-double");
    assert_eq!(SsStmDoubleConflict::ID, "ss-stm-double-conflict");
    assert_eq!(SsStmMultiCellDouble::ID, "ss-stm-multi-cell-double");
    assert_eq!(SsStmPrime::ID, "ss-stm-prime");
    assert_eq!(SsStmDoublePrime::ID, "ss-stm-double-prime");
    assert_eq!(SsStmPrimeTable::ID, "ss-stm-prime-table");
    let mut fixed = SsStmAdaptive::scratch::<0, 0>();
    let mut tracked = SsStmDoubleConflict::scratch::<0, 0>();
    let mut prime = SsStmPrime::scratch::<0, 0>();
    let mut double_prime = SsStmDoublePrime::scratch::<0, 0>();
    let mut table = SsStmPrimeTable::scratch::<0, 0>();
    let mut history = SsStmHistory::default();
    assert_eq!(history.score(), 0);
    for n in 1..=40 {
        history.conflict();
        fixed.history = history;
        tracked.history = history;
        prime.history = history;
        double_prime.history = history;
        table.history = history;
        assert_eq!(history.score(), n.min(31));
        let counts = [0, 1, 2, 3, 4, 5, 6, u32::MAX];
        let waits = [0, 2, 4, 8, 16, 32, 32, 32];
        for (reason, enabled) in [
            (Begin, false),
            (ReadConflict, n >= 16),
            (WriteLock, n >= 2),
            (Validation, n >= 2),
            (ClockReservation, false),
        ] {
            for (count, wait) in counts.into_iter().zip(waits) {
                let base = if enabled { wait } else { 0 };
                assert_eq!(SsStmAdaptive::retry_spins(&fixed, reason, count), base);
                assert_eq!(SsStmDouble::retry_spins(&fixed, reason, count), base * 2);
                assert_eq!(
                    SsStmDoubleConflict::retry_spins(&tracked, reason, count),
                    base * 2
                );
                assert_eq!(
                    SsStmMultiCellDouble::retry_spins(&tracked, reason, count),
                    base * 2
                );
                assert_eq!(
                    SsStmPrimeTable::retry_spins(&table, reason, count),
                    if enabled {
                        [0, 3, 5, 13, 23, 61][count.min(5) as usize]
                    } else {
                        0
                    }
                );
                let previous = prime.sequence.phase.get();
                let a = SsStmPrime::retry_spins(&prime, reason, count);
                let b = SsStmDoublePrime::retry_spins(&double_prime, reason, count);
                let next = if base == 0 {
                    previous
                } else {
                    (previous + 53) % 131
                };
                assert_eq!(prime.sequence.phase.get(), next);
                assert_eq!(double_prime.sequence.phase.get(), next);
                assert!((base / 2..=3 * base / 2).contains(&a));
                assert!((base..=3 * base).contains(&b));
            }
        }
    }
    for n in 1..=17 {
        history.success();
        let score = 31u8.saturating_sub(2 * n);
        assert_eq!(history.score(), score);
        assert_eq!(history.waits_on_read(), score >= 16);
        assert_eq!(history.waits_on_write(), score >= 2);
    }
}

#[test]
fn prime_tables_have_32_distinct_fixed_rows_and_complementary_seed_pairs() {
    type B = SsStmPrimeTable;
    let mut scratch = B::scratch::<0, 0>();
    for _ in 0..2 {
        B::record_attempt(&mut scratch, Err(Fault::Conflict(WriteLock)));
    }
    let delays = |s: &AdaptiveScratch<0, 0, PrimeTable>| {
        [1, 2, 3, 4, u32::MAX].map(|count| B::retry_spins(s, WriteLock, count))
    };
    let rows: [[u32; 5]; 32] = core::array::from_fn(|seed| {
        B::seed_backoff(&mut scratch, seed as u32);
        let row = delays(&scratch);
        assert_eq!(delays(&scratch), row);
        B::seed_backoff(&mut scratch, seed as u32 | !31);
        assert_eq!(delays(&scratch), row);
        row
    });
    for (i, row) in rows.iter().enumerate() {
        assert!(!rows[..i].contains(row));
        assert!(row.iter().all(|&delay| delay <= 67));
        let low = [3, 5, 13, 23, 61];
        let high = [5, 11, 19, 41, 67];
        for j in 0..5 {
            let upper = (i % 2 == 1) != (j != 0 && (i >> j) % 2 == 1);
            assert_eq!(row[j], if upper { high[j] } else { low[j] });
            assert_eq!(row[j] + rows[i ^ 1][j], 2 * (4 << j));
        }
    }
}

#[test]
fn prime_delays_visit_each_phase_once_and_preserve_the_mean() {
    let mut seed = 0;
    for p in (131..=251u16).filter(|p| (2..*p).all(|i| !p.is_multiple_of(i))) {
        let sequence = PrimeSequence::seeded(seed);
        assert_eq!(sequence.period, p);
        let initial = sequence.phase.get();
        assert_eq!(initial, (seed * 97 % u32::from(p)) as u16);
        for n in [2, 4, 8, 16, 32, 64] {
            let mut visited = [false; 251];
            let mut total = 0;
            for _ in 0..p {
                let delay = sequence.spins(n);
                let phase = sequence.phase.get();
                assert!(phase < p);
                assert!(!core::mem::replace(&mut visited[usize::from(phase)], true));
                let distance = u32::from(phase.abs_diff(p / 2));
                let offset = (distance * n + 128) / 256;
                assert_eq!(
                    delay,
                    if phase < p / 2 {
                        n - offset
                    } else {
                        n + offset
                    }
                );
                assert!((n / 2..=3 * n / 2).contains(&delay));
                total += delay;
            }
            assert_eq!(sequence.phase.get(), initial);
            assert_eq!(total, u32::from(p) * n);
        }
        seed += 1;
    }
    assert_eq!(seed as usize, PERIODS.len());
}

#[test]
fn prime_sequences_are_reproducible_and_advance_only_for_the_waiting_worker() {
    type B = SsStmDoublePrime;
    let [mut a, mut b] = [(); 2].map(|_| B::scratch::<1, 1>());
    for _ in 0..2 {
        B::record_attempt(&mut a, Err(Fault::Conflict(WriteLock)));
    }
    for seed in [0, 1, u32::MAX] {
        B::seed_backoff(&mut a, seed);
        B::seed_backoff(&mut b, seed);
        let initial = b.sequence.phase.get();
        let p = u32::from(PERIODS[(seed % 23) as usize]);
        assert_eq!(
            u32::from(initial),
            ((u64::from(seed) * 97) % u64::from(p)) as u32
        );
        assert_eq!(a.history.score(), 2);
        B::retry_backoff_with_scratch(&a, WriteLock, u32::MAX);
        assert_eq!(
            u32::from(a.sequence.phase.get()),
            (u32::from(initial) + 53) % p
        );
        assert_eq!(b.sequence.phase.get(), initial);
        assert_eq!(b.history.score(), 0);
        B::seed_backoff(&mut a, seed);
        for _ in 0..=p {
            assert_eq!(a.sequence.spins(64), b.sequence.spins(64));
        }
    }
}

#[test]
fn adaptive_history_survives_cleanup_and_is_private_to_each_scratch() {
    check_adaptive_history::<SsStmAdaptive, _>();
    check_adaptive_history::<SsStmDouble, _>();
    check_adaptive_history::<SsStmPrime, _>();
    check_adaptive_history::<SsStmDoublePrime, _>();
    check_adaptive_history::<SsStmPrimeTable, _>();
}

fn check_adaptive_history<B, S>()
where
    B: Rebase<Store<2> = Store<2>, Scratch<2, 1> = AdaptiveScratch<2, 1, S>>,
{
    let mut store = B::init([1, 2]);
    store.cells[1].version.store(u32::MAX - 1, SeqCst);
    let [mut scratch, mut other] = [(); 2].map(|_| B::scratch::<2, 1>());

    // Force a stale write, including one final conflict with no retry.
    for attempt in 1..=3 {
        let mut tx = B::begin::<2, 2, 1>(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(attempt));
        tx.write(0, 99).unwrap();
        let mut writer = B::begin::<2, 2, 1>(&store, &mut other).unwrap();
        writer.write(0, attempt + 1).unwrap();
        writer.commit().unwrap();
        let result = tx.commit();
        assert_eq!(result, Err(Fault::Conflict(WriteLock)));
        B::record_attempt::<2, 1>(&mut scratch, result);
        assert_eq!(u32::from(scratch.history.score()), attempt);
        if attempt < 3 {
            B::retry_backoff_with_scratch::<2, 1>(&scratch, WriteLock, attempt);
        }
        assert_eq!(other.history.score(), 0);
    }
    let mut tx = B::begin::<2, 2, 1>(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(2));
    tx.write(1, 20).unwrap();
    let result = tx.commit();
    assert_eq!(result, Err(Fault::VersionExhausted));
    B::record_attempt::<2, 1>(&mut scratch, result);
    assert_eq!(scratch.history.score(), 3);
    assert_eq!(versions(&store), [6, u32::MAX - 1]);

    B::rebase::<2>(&mut store).unwrap();
    let mut reuse = B::begin::<2, 2, 1>(&store, &mut scratch).unwrap();
    reuse.prefetch_reads(&[0, 1]);
    assert_eq!(reuse.read(0), Ok(4));
    assert_eq!(reuse.read(1), Ok(2));
    reuse.write(1, 5).unwrap();
    reuse.commit().unwrap();
    B::record_attempt::<2, 1>(&mut scratch, Ok(()));
    assert_eq!(scratch.history.score(), 1);
    assert_eq!(other.history.score(), 0);
    assert_eq!(B::into_values::<2>(store), [4, 5]);
}

#[test]
fn growing_wait_is_bounded_even_for_an_untrusted_conflict_count() {
    assert_eq!(
        [0, 1, 2, 3, 4, 5, 6, 7, 8, u32::MAX].map(Growing::spins),
        [0, 0, 0, 2, 4, 8, 16, 32, 32, 32]
    );
    let store = SsStmGrowing::init([1]);
    let mut scratch = SsStmGrowing::scratch::<1, 1>();
    let mut tx = SsStmGrowing::begin(&store, &mut scratch).unwrap();
    tx.prepare_retry(0, u32::MAX).unwrap();
    assert_eq!(versions(&store), [0]);
    assert_eq!(tx.read(0), Ok(1));
    tx.write(0, 2).unwrap();
    tx.commit().unwrap();
    assert_eq!(versions(&store), [2]);
    assert_eq!(SsStmGrowing::into_values(store), [2]);
}

#[test]
fn two_early_locks_with_equal_versions_do_not_confer_ownership_of_each_other() {
    let store = SsStmEarly::init([1, 2]);
    let [mut a, mut b] = [(); 2].map(|_| SsStmEarly::scratch::<2, 1>());
    let mut holder = SsStmEarly::begin(&store, &mut a).unwrap();
    holder.prepare_retry(0, 1).unwrap();
    holder.write(0, 10).unwrap();

    let mut tx = SsStmEarly::begin(&store, &mut b).unwrap();
    assert_eq!(tx.prepare_retry(0, 1), Err(Fault::Conflict(WriteLock)));
    tx.abort();
    let mut tx = SsStmEarly::begin(&store, &mut b).unwrap();
    tx.prepare_retry(1, 1).unwrap();
    tx.prefetch_reads(&[1, 0]);
    assert_eq!(tx.read(1), Ok(2));
    assert_eq!(tx.read(0), Err(Fault::Conflict(ReadConflict)));
    drop(tx);

    let mut tx = SsStmEarly::begin(&store, &mut b).unwrap();
    tx.write(0, 20).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(versions(&store), [1, 0]);
    holder.abort();
    let mut tx = SsStmEarly::begin(&store, &mut b).unwrap();
    tx.prepare_retry(0, 1).unwrap();
    assert_eq!(tx.read(0), Ok(1));
    tx.commit().unwrap();
    assert_eq!(versions(&store), [0, 0]);
    assert_eq!(SsStmEarly::into_values(store), [1, 2]);
}

#[test]
fn early_lock_still_requires_validation_on_extension_and_at_commit() {
    for extend in [true, false] {
        let store = SsStmEarly::init([0, 60, 40]);
        let mut scratch = SsStmEarly::scratch::<3, 1>();
        let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
        tx.prepare_retry(0, 1).unwrap();
        tx.prefetch_reads(&[0, 1]);
        assert_eq!(tx.read(0), Ok(0));
        assert_eq!(tx.read(1), Ok(60));
        tx.write(0, 1).unwrap();
        let mut other = SsStm::scratch::<0, 2>();
        let mut writer = SsStm::begin(&store, &mut other).unwrap();
        writer.write(1, 30).unwrap();
        writer.write(2, 70).unwrap();
        writer.commit().unwrap();
        if extend {
            assert_eq!(tx.read(2), Err(Fault::Conflict(ReadConflict)));
            tx.abort();
        } else {
            assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
        }
        assert_eq!(versions(&store), [0, 2, 2]);
        let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
        tx.prepare_retry(0, 1).unwrap();
        assert_eq!(tx.read(1), Ok(30));
        tx.write(0, 2).unwrap();
        tx.commit().unwrap();
        assert_eq!(SsStmEarly::into_values(store), [2, 30, 70]);
    }
}

#[test]
fn early_lock_at_the_last_version_allows_read_only_and_rejects_publication() {
    let store = SsStmEarly::init([1]);
    store.cells[0].version.store(u32::MAX - 1, SeqCst);
    let mut scratch = SsStmEarly::scratch::<1, 1>();
    for update in [true, false] {
        let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
        tx.prepare_retry(0, 1).unwrap();
        assert_eq!(versions(&store), [u32::MAX]);
        assert_eq!(tx.read(0), Ok(1));
        if update {
            tx.write(0, 2).unwrap();
            assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        } else {
            tx.commit().unwrap();
        }
        assert_eq!(versions(&store), [u32::MAX - 1]);
    }
    assert_eq!(SsStmEarly::into_values(store), [1]);
}

#[test]
fn invalid_late_or_inaccurate_retry_hints_cannot_replace_live_logs() {
    let store = SsStmEarly::init([1, 2]);
    store.cells[1].version.store(4, SeqCst);
    let mut scratch = SsStmEarly::scratch::<1, 2>();
    for write_first in [false, true] {
        let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
        tx.prepare_retry(1, 1).unwrap();
        if write_first {
            tx.write(1, 20).unwrap();
        }
        assert_eq!(tx.write(0, 10), Err(Fault::Conflict(WriteLock)));
        tx.abort();
        assert_eq!(versions(&store), [0, 4]);
    }
    let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
    tx.prepare_retry(usize::MAX, 1).unwrap();
    tx.prepare_retry(0, 1).unwrap();
    assert_eq!(versions(&store), [0, 4]);
    tx.abort();
    let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
    tx.prefetch_reads(&[1]);
    tx.prepare_retry(1, 1).unwrap();
    assert_eq!(tx.read(1), Ok(2));
    tx.prepare_retry(0, 1).unwrap();
    assert_eq!(versions(&store), [0, 4]);
    tx.abort();
    let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
    tx.write(1, 3).unwrap();
    tx.prepare_retry(0, 1).unwrap();
    assert_eq!(versions(&store), [0, 4]);
    tx.commit().unwrap();
    assert_eq!(versions(&store), [0, 6]);
    assert_eq!(SsStmEarly::into_values(store), [1, 3]);
}

#[test]
fn early_hints_preserve_capacity_and_bounds_faults() {
    let store = SsStmEarly::init([1, 2]);
    let mut zero = SsStmEarly::scratch::<0, 0>();
    let mut tx = SsStmEarly::begin(&store, &mut zero).unwrap();
    tx.prepare_retry(0, 1).unwrap();
    assert_eq!(tx.write(0, 3), Err(Fault::WriteFull));
    tx.abort();
    let mut scratch = SsStmEarly::scratch::<0, 1>();
    let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
    tx.prepare_retry(0, 1).unwrap();
    assert_eq!(tx.read(0), Err(Fault::ReadFull));
    tx.abort();
    for (slot, fault) in [(1, Fault::WriteFull), (2, Fault::OutOfBounds)] {
        let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
        tx.prepare_retry(0, 1).unwrap();
        tx.write(0, 3).unwrap();
        assert_eq!(tx.read(0), Ok(3));
        assert_eq!(tx.write(slot, 4), Err(fault));
        drop(tx);
        assert_eq!(versions(&store), [0, 0]);
    }
    let mut tx = SsStmEarly::begin(&store, &mut scratch).unwrap();
    tx.prepare_retry(1, 1).unwrap();
    tx.write(1, 5).unwrap();
    tx.commit().unwrap();
    assert_eq!(SsStmEarly::into_values(store), [1, 5]);
}
