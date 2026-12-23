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
