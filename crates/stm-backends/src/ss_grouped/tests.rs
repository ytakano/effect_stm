extern crate std;

use super::*;
use crate::atomic::Step;
use core::sync::atomic::Ordering::SeqCst;
use std::sync::LazyLock;
use stm_spi::VersionFamily;

struct Pairs;
impl VersionGroups for Pairs {
    const FAMILIES: &'static [VersionFamily] = &[VersionFamily {
        rows: 2,
        columns: &[(1, 2), (2, 2)],
    }];
}

struct Cyclic;
impl VersionGroups for Cyclic {
    const FIXED: &'static [(usize, usize)] = &[(0, 2), (1, 0), (2, 0), (3, usize::MAX)];
}

struct Identity;
impl VersionGroups for Identity {}

// Exercise the compiled index configuration even in tiny fixtures.
type B = GroupedSsStmWithCountersFor<Pairs, true>;
const READ: Fault = Fault::Conflict(ConflictReason::Read);
const LOCK: Fault = Fault::Conflict(ConflictReason::WriteLock);
const VALIDATION: Fault = Fault::Conflict(ConflictReason::Validation);

fn versions<const N: usize, M>(db: &Store<N, M>) -> [u64; N] {
    db.cells.each_ref().map(|cell| cell.version.load(SeqCst))
}

fn values<const N: usize, M>(db: &Store<N, M>) -> [u32; N] {
    db.cells.each_ref().map(|cell| cell.value.load(SeqCst))
}

fn update<const N: usize, M: VersionGroups>(
    db: &Store<N, M>,
    writes: &[(usize, u32)],
) -> Result<(), Fault> {
    let mut scratch = GroupedSsStm::<M>::scratch::<0, N>();
    let mut tx = GroupedSsStm::<M>::begin(db, &mut scratch)?;
    for &(slot, value) in writes {
        tx.write(slot, value)?;
    }
    tx.commit()
}

#[test]
fn arbitrary_mapping_is_direct_and_bounds_checked_for_values_and_versions() {
    type T = GroupedSsStm<Cyclic>;
    let mut db = T::init([7, 8, 9, 10, 11]);
    for (slot, group) in [2usize, 0, 0, 3, 4].into_iter().enumerate() {
        assert_eq!(db.head(slot), group);
    }
    let mut scratch = T::scratch::<5, 5>();
    let mut tx = T::begin(&db, &mut scratch).unwrap();
    for i in 0..5 {
        assert_eq!(tx.read(i), Ok(i as u32 + 7));
        tx.write(i, 8 + i as u32).unwrap();
    }
    tx.commit().unwrap();
    assert_eq!(versions(&db), [2, 0, 2, 2, 2]);
    db.cells[4].version.store(3, SeqCst);
    assert_eq!(T::rebase(&mut db), Err(RebaseError::Locked));
    assert_eq!(versions(&db), [2, 0, 2, 2, 3]);
    db.cells[4].version.store(2, SeqCst);
    T::rebase(&mut db).unwrap();
    assert_eq!(versions(&db), [0; 5]);
    assert_eq!(T::take_counters(&mut scratch), None);
    assert_eq!(T::into_values(db), [8, 9, 10, 11, 12]);
}

#[test]
fn logical_capacity_counts_members_and_retains_reads_across_branch_restore() {
    let db = B::init([3, 4, 5, 6, 7]);
    let mut scratch = B::scratch::<2, 2>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.write(1, 8).unwrap();
    assert_eq!(tx.read(1), Ok(8));
    assert_eq!(tx.read_count(), 0);
    let mut saved = [0];
    assert_eq!(tx.save_writes(&mut saved), Some(1));
    tx.write(1, 9).unwrap();
    tx.write(2, 10).unwrap();
    assert_eq!(tx.read(2), Ok(10));
    assert_eq!(tx.read(3), Ok(6));
    assert_eq!(tx.save_writes(&mut saved), None);
    assert_eq!(saved, [8]);
    assert!(!tx.restore_writes(&[0, 0, 0]));
    assert!(tx.restore_writes(&saved));
    assert_eq!(tx.read(1), Ok(8));
    assert_eq!(tx.read(2), Ok(5));
    assert_eq!(tx.read(2), Ok(5));
    assert_eq!((tx.read_count(), tx.write_count()), (2, 1));
    let log = tx.access().unwrap();
    assert_eq!((log.read_slot(0), log.read_slot(1)), (Some(3), Some(2)));
    assert_eq!((log.read_slot(2), log.write_slot(1)), (None, None));
    assert_eq!(log.write_slot(0), Some(1));
    update(&db, &[(4, 11)]).unwrap();
    assert_eq!(tx.commit(), Err(VALIDATION));
    assert_eq!(B::last_conflict_slot(&scratch), Some(3));
    assert_eq!(values(&db), [3, 4, 5, 6, 11]);
    assert_eq!(versions(&db), [0, 0, 0, 2, 0]);
    assert_eq!(
        B::take_counters(&mut scratch).unwrap().cas_attempts,
        Some(1)
    );
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(4));
    assert_eq!(tx.read(2), Ok(5));
    assert_eq!(tx.read(1), Ok(4));
    assert_eq!(tx.read(3), Err(Fault::ReadFull));
    tx.abort();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.write(1, 12).unwrap();
    tx.write(2, 13).unwrap();
    tx.write(1, 14).unwrap();
    assert_eq!(tx.write(3, 15), Err(Fault::WriteFull));
    tx.abort();
    assert_eq!(values(&db), [3, 4, 5, 6, 11]);
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.write(1, 5).unwrap();
    tx.write(2, 7).unwrap();
    tx.commit().unwrap();
    assert_eq!(B::last_conflict_slot(&scratch), None);
    assert_eq!(B::into_values(db), [3, 5, 7, 6, 11]);
}

#[test]
fn stale_sibling_is_never_hidden_by_an_own_lock_even_for_an_earlier_blind_write() {
    for blind_first in [true, false] {
        let db = B::init([0, 2, 3, 4, 5]);
        let mut scratch = B::scratch::<1, 2>();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        if blind_first {
            tx.write(2, 1).unwrap();
        }
        assert_eq!(tx.read(1), Ok(2));
        if !blind_first {
            tx.write(2, 1).unwrap();
        }
        tx.write(0, 9).unwrap();
        update(&db, &[(1, 8)]).unwrap();
        assert_eq!(tx.commit(), Err(LOCK));
        assert_eq!(B::last_conflict_slot(&scratch), Some(1));
        assert_eq!(versions(&db), [0, 2, 0, 0, 0]);
        assert_eq!(values(&db), [0, 8, 3, 4, 5]);
        assert_eq!(
            B::take_counters(&mut scratch).unwrap().cas_attempts,
            Some(2)
        );
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        tx.write(2, 7).unwrap();
        assert_eq!(tx.read(1), Ok(8));
        tx.commit().unwrap();
        assert_eq!(versions(&db), [0, 4, 0, 0, 0]);
        assert_eq!(B::into_values(db), [0, 8, 7, 4, 5]);
    }
}

#[test]
fn both_bit_filters_require_exact_matches_and_read_only_needs_no_final_pass() {
    type B = GroupedSsStmWithCounters<Pairs>;
    let db = B::init([2; 65]);
    let mut scratch = B::scratch::<2, 0>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(2));
    assert_eq!(tx.read(64), Ok(2));
    assert_eq!(tx.read_count(), 2);
    tx.commit().unwrap();
    let counters = B::take_counters(&mut scratch).unwrap();
    assert_eq!(counters.validations, Some(2));
    assert_eq!(counters.scanned_entries, Some(3));
    assert_eq!(counters.cas_attempts, Some(0));
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(2));
    update(&db, &[(0, 3), (64, 3)]).unwrap();
    assert_eq!(tx.read(64), Err(READ));
    tx.abort();
}

#[test]
fn candidate_checks_detect_changes_to_a_sibling_before_returning_the_value() {
    static DB: LazyLock<Store<5, Pairs>> = LazyLock::new(|| B::init([1; 5]));
    struct Race;
    impl Observer for Race {
        fn step(step: Step) {
            if matches!(step, Step::Candidate(2, 1)) {
                let _ = update(&DB, &[(1, 42)]);
            }
        }
    }
    type T = Engine<Race, Pairs, Counts, index::Selected<true>>;
    let mut scratch = T::scratch::<2, 1>();
    let mut tx = T::begin(&DB, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(1));
    assert_eq!(tx.read(2), Err(READ));
    assert_eq!(tx.read_count(), 1);
    tx.abort();
    assert_eq!(T::last_conflict_slot(&scratch), Some(1));
    assert_eq!(versions(&DB), [0, 2, 0, 0, 0]);
    let mut tx = B::begin(&DB, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(42));
    assert_eq!(tx.read(2), Ok(1));
    tx.commit().unwrap();
}

#[test]
fn a_repeat_or_sibling_must_not_mix_two_publications() {
    for second in [1, 2, 3] {
        let db = B::init([0, 60, 40, 40]);
        let mut scratch = B::scratch::<2, 0>();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(1), Ok(60));
        update(&db, &[(1, 30), (2, 70), (3, 70)]).unwrap();
        assert_eq!(tx.read(second), Err(READ));
        tx.abort();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(1), Ok(30));
        assert_eq!(tx.read(2), Ok(70));
        tx.commit().unwrap();
    }
}

#[test]
fn explicit_drop_restores_exactly_the_held_prefix_and_zero_sized_logs_work() {
    let db = B::init([1, 2, 3, 4]);
    let mut scratch = B::scratch::<0, 3>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.write(3, 7).unwrap();
    tx.write(2, 8).unwrap();
    tx.write(0, 9).unwrap();
    assert_eq!(tx.plan_writes(), (3, false));
    tx.acquire(0).unwrap();
    tx.acquire(1).unwrap();
    assert_eq!(versions(&db), [1, 1, 0, 0]);
    assert_eq!(update(&db, &[(1, 6)]), Err(LOCK));
    let mut other = B::scratch::<1, 0>();
    let mut reader = B::begin(&db, &mut other).unwrap();
    assert_eq!(reader.read(2), Err(READ));
    assert_eq!(reader.read_count(), 0);
    reader.abort();
    assert_eq!(B::last_conflict_slot(&other), Some(1));
    update(&db, &[(3, 5)]).unwrap();
    drop(tx);
    assert_eq!(versions(&db), [0, 0, 0, 2]);
    assert_eq!(values(&db), [1, 2, 3, 5]);
    assert_eq!(
        B::take_counters(&mut scratch).unwrap().cas_attempts,
        Some(2)
    );
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.write(1, 42).unwrap();
    tx.commit().unwrap();
    assert_eq!(B::into_values(db), [1, 42, 3, 5]);
    let first = B::init([]);
    let second = B::init([]);
    assert!(!core::ptr::eq(&first, &second));
    let mut scratch = B::scratch::<0, 0>();
    let mut tx = B::begin(&first, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Err(Fault::OutOfBounds));
    tx.abort();
    let mut tx = B::begin(&second, &mut scratch).unwrap();
    assert_eq!(tx.write(usize::MAX, 0), Err(Fault::OutOfBounds));
    tx.abort();
    B::begin(&first, &mut scratch).unwrap().commit().unwrap();
}

#[test]
fn lock_order_follows_heads_and_publication_follows_final_validation() {
    use Step::{Candidate, Cas64, Load, Load64, Store, Store64};
    std::thread_local! {
        static EVENTS: core::cell::RefCell<([Step;32],usize)> =
            const { core::cell::RefCell::new(([Load(0);32],0)) };
    }
    struct Trace;
    impl Observer for Trace {
        fn step(step: Step) {
            EVENTS.with_borrow_mut(|(events, len)| {
                if let Some(cell) = events.get_mut(*len) {
                    *cell = step;
                    *len += 1;
                }
            });
        }
    }
    struct Interleaved;
    impl VersionGroups for Interleaved {
        // A logical sort would split head 1 around the write to slot 3.
        const FIXED: &'static [(usize, usize)] = &[(2, 1), (4, 1)];
    }
    type T = Engine<Trace, Interleaved, Counts, index::Selected<true>>;
    let db = T::init([1; 5]);
    db.cells[1].version.store(4, SeqCst);
    db.cells[3].version.store(8, SeqCst);
    let mut scratch = T::scratch::<3, 3>();
    let mut tx = T::begin(&db, &mut scratch).unwrap();
    tx.write(3, 5).unwrap();
    tx.write(4, 3).unwrap();
    assert_eq!(tx.read(1), Ok(1));
    assert_eq!(tx.read(0), Ok(1));
    tx.write(1, 2).unwrap();
    tx.commit().unwrap();
    EVENTS.with_borrow(|(events, len)| {
        let steps = &events[..*len];
        // Validate the read-only group after taking both write locks.
        assert_eq!(
            &steps[..11],
            &[
                Load64(4),
                Candidate(1, 1),
                Load64(4),
                Load64(0),
                Load64(4),
                Candidate(0, 1),
                Load64(0),
                Cas64(Ok(4)),
                Load64(8),
                Cas64(Ok(8)),
                Load64(0),
            ]
        );
        // The value log stays in insertion order, while releases follow heads.
        assert_eq!(
            &steps[11..],
            &[Store(5), Store(3), Store(2), Store64(6), Store64(10)]
        );
    });
    assert_eq!(T::into_values(db), [1, 2, 1, 5, 3]);
}

#[test]
fn group_ceiling_is_shared_by_siblings_and_rebase_preserves_the_last_success() {
    struct Tiny;
    impl Observer for Tiny {
        const COUNTER_LIMIT: u64 = 2;
        fn step(_: Step) {}
    }
    type T = Engine<Tiny, Pairs, Counts, index::Selected<true>>;
    let mut db = T::init([1, 2, 3]);
    let mut scratch = B::scratch::<2, 2>();
    let mut tx = T::begin(&db, &mut scratch).unwrap();
    tx.write(1, 4).unwrap();
    tx.write(2, 6).unwrap();
    tx.commit().unwrap();
    assert_eq!(versions(&db), [0, 2, 0]);
    let mut tx = T::begin(&db, &mut scratch).unwrap();
    tx.write(0, 9).unwrap();
    tx.write(2, 9).unwrap();
    assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
    assert_eq!(versions(&db), [0, 2, 0]);
    let mut tx = T::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(4));
    assert_eq!(tx.read(2), Ok(6));
    tx.commit().unwrap();
    T::rebase(&mut db).unwrap();
    let mut tx = T::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(2), Ok(6));
    tx.write(2, 7).unwrap();
    tx.commit().unwrap();
    assert_eq!(versions(&db), [0, 2, 0]);
    assert_eq!(T::into_values(db), [1, 4, 7]);
}

#[cfg(feature = "test-hooks")]
#[test]
fn fixed_fixture_has_two_real_advances_per_group() {
    use crate::model::FixedFixture;
    let mut db = B::near_boundary([1; 3]);
    update(&db, &[(1, 2), (2, 3)]).unwrap();
    update(&db, &[(1, 3), (2, 5)]).unwrap();
    assert_eq!(versions(&db)[1], u64::MAX - 1);
    assert_eq!(update(&db, &[(2, 6)]), Err(Fault::VersionExhausted));
    assert_eq!(versions(&db)[1], u64::MAX - 1);
    assert_eq!(values(&db), [1, 3, 5]);
    B::rebase(&mut db).unwrap();
    update(&db, &[(2, 6)]).unwrap();
    assert_eq!(B::into_values(db), [1, 3, 6]);
}

#[test]
fn same_engine_counts_group_and_identity_passes_including_empty_ones() {
    fn run<M: VersionGroups>(groups: u64) {
        type T<M> = GroupedSsStmWithCounters<M>;
        let db = T::<M>::init([0; 5]);
        let mut scratch = T::<M>::scratch::<4, 4>();
        let mut tx = T::<M>::begin(&db, &mut scratch).unwrap();
        for slot in 1..5 {
            assert_eq!(tx.read(slot), Ok(0));
            tx.write(slot, 1).unwrap();
            assert_eq!(tx.read(slot), Ok(1));
        }
        assert_eq!((tx.read_count(), tx.write_count()), (4, 4));
        tx.commit().unwrap();
        let counts = T::<M>::take_counters(&mut scratch).unwrap();
        assert_eq!(counts.validations, Some(groups + 1));
        assert_eq!(counts.cas_attempts, Some(groups));
        let mut tx = T::<M>::begin(&db, &mut scratch).unwrap();
        tx.write(0, 0).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            T::<M>::take_counters(&mut scratch),
            Some(Counters {
                validations: Some(1),
                cas_attempts: Some(1),
                scanned_entries: Some(0)
            })
        );
        assert_eq!(versions(&db)[0], 2);
        assert_eq!(T::<M>::into_values(db), [0, 1, 1, 1, 1]);
    }
    run::<Pairs>(2);
    run::<Identity>(4);
}

#[test]
fn pending_write_collisions_and_stale_bits_after_restore_require_exact_slots() {
    let db = B::init([3; 65]);
    let mut scratch = B::scratch::<1, 2>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.write(0, 4).unwrap();
    let mut saved = [0];
    assert_eq!(tx.save_writes(&mut saved), Some(1));
    tx.write(64, 5).unwrap();
    tx.write(0, 6).unwrap();
    assert_eq!(tx.read(0), Ok(6));
    assert_eq!(tx.read(64), Ok(5));
    assert!(tx.restore_writes(&saved));
    assert_eq!(tx.read(0), Ok(4));
    assert_eq!(tx.read(64), Ok(3));
    tx.write(64, 7).unwrap();
    assert_eq!(tx.read(64), Ok(7));
    tx.commit().unwrap();
    let image = B::into_values(db);
    assert_eq!((image[0], image[64]), (4, 7));
}

#[test]
fn value_aba_invalidates_a_sibling_and_failed_read_keeps_the_log_unchanged() {
    let db = B::init([0, 1, 2]);
    let mut scratch = B::scratch::<2, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(1));
    tx.write(0, 99).unwrap();
    update(&db, &[(1, 9)]).unwrap();
    update(&db, &[(1, 1)]).unwrap();
    assert_eq!(tx.read(2), Err(READ));
    assert_eq!(tx.read_count(), 1);
    tx.abort();
    assert_eq!(B::last_conflict_slot(&scratch), Some(1));
    assert_eq!(versions(&db), [0, 4, 0]);
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(2), Ok(2));
    tx.commit().unwrap();
    assert_eq!(B::into_values(db), [0, 1, 2]);
}

#[test]
fn blind_cas_lost_after_sampling_releases_the_acquired_prefix() {
    static DB: LazyLock<Store<5, Pairs>> = LazyLock::new(|| B::init([1; 5]));
    struct Race;
    impl Observer for Race {
        fn step(step: Step) {
            if step == Step::Load64(2) {
                let _ = update(&DB, &[(3, 10)]);
            }
        }
    }
    type T = Engine<Race, Pairs, Counts, index::Selected<true>>;
    DB.cells[3].version.store(2, SeqCst);
    let mut scratch = T::scratch::<0, 3>();
    let mut tx = T::begin(&DB, &mut scratch).unwrap();
    tx.write(1, 2).unwrap();
    tx.write(2, 3).unwrap();
    tx.write(4, 4).unwrap();
    assert_eq!(tx.commit(), Err(LOCK));
    assert_eq!(T::last_conflict_slot(&scratch), Some(3));
    assert_eq!(values(&DB), [1, 1, 1, 10, 1]);
    assert_eq!(versions(&DB), [0, 0, 0, 4, 0]);
    let mut tx = T::begin(&DB, &mut scratch).unwrap();
    tx.write(2, 3).unwrap();
    tx.write(4, 4).unwrap();
    tx.commit().unwrap();
    assert_eq!(versions(&DB), [0, 2, 0, 6, 0]);
}

#[test]
fn zero_capacity_and_invalid_slots_publish_nothing() {
    let db = B::init([1; 3]);
    let mut scratch = B::scratch::<0, 0>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(2), Err(Fault::ReadFull));
    tx.abort();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.write(2, 42), Err(Fault::WriteFull));
    tx.abort();
    let mut scratch = B::scratch::<1, 1>();
    for slot in [3, usize::MAX] {
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        tx.write(1, 2).unwrap();
        assert_eq!(tx.read(slot), Err(Fault::OutOfBounds));
        tx.abort();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        tx.write(1, 2).unwrap();
        assert_eq!(tx.write(slot, 3), Err(Fault::OutOfBounds));
        tx.abort();
    }
    assert_eq!(versions(&db), [0; 3]);
    assert_eq!(B::into_values(db), [1; 3]);
}

#[test]
fn malformed_descriptions_keep_the_first_valid_assignment_across_rebase() {
    struct Overlap;
    impl VersionGroups for Overlap {
        const FIXED: &'static [(usize, usize)] = &[
            (usize::MAX, 0),
            (0, 12),
            (0, 0),
            (0, 2),
            (4, 2),
            (4, 3),
            (6, usize::MAX),
        ];
        const FAMILIES: &'static [VersionFamily] = &[
            VersionFamily {
                rows: usize::MAX,
                columns: &[(0, 4), (1, 4), (2, 4), (1, 4)],
            },
            VersionFamily {
                rows: 1,
                columns: &[(0, 0), (2, 0), (11, 0), (3, 0), (7, 0)],
            },
            VersionFamily {
                rows: usize::MAX,
                columns: &[(usize::MAX, usize::MAX), (12, 2)],
            },
        ];
    }
    type T = GroupedSsStm<Overlap>;
    let mut db = T::init([1; 12]);
    // Slot 4 points to physical head 2 even though slot 2 uses head 1.
    let expected = [0, 1, 1, 11, 2, 5, 5, 11, 8, 8, 8, 11];
    assert_eq!(core::array::from_fn(|i| db.head(i)), expected);
    update(
        &db,
        &[(0, 3), (2, 4), (3, 5), (4, 6), (5, 7), (6, 8), (10, 9)],
    )
    .unwrap();
    assert_eq!(versions(&db), [2, 2, 2, 0, 0, 2, 0, 0, 2, 0, 0, 2]);
    T::rebase(&mut db).unwrap();
    assert_eq!(core::array::from_fn(|i| db.head(i)), expected);
    assert_eq!(versions(&db), [0; 12]);
    update(&db, &[(4, 10), (7, 11)]).unwrap();
    assert_eq!(versions(&db), [0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 2]);
    assert_eq!(T::into_values(db), [3, 1, 4, 5, 10, 7, 8, 11, 1, 1, 9, 1]);
}

#[test]
fn mapping_uses_existing_cell_padding_on_wide_targets() {
    assert_eq!(size_of::<Cell>(), 16);
    if align_of::<AtomicVersion>() == 8 {
        assert_eq!(
            size_of::<Store<1024, Pairs>>(),
            size_of::<<crate::SsStm as Backend>::Store<1024>>()
        );
    }
}

#[cfg(target_pointer_width = "64")]
#[test]
fn grouped_scratch_matches_per_cell_storage_for_reads_and_writes() {
    fn compare<const R: usize, const W: usize>() {
        assert_eq!(
            size_of::<<GroupedSsStm<Pairs> as Backend>::Scratch<R, W>>(),
            size_of::<<crate::SsStm as Backend>::Scratch<R, W>>(),
        );
        assert_eq!(
            size_of::<<GroupedSsStmWithCounters<Pairs> as Backend>::Scratch<R, W>>(),
            size_of::<<crate::SsStmWithCounters as Backend>::Scratch<R, W>>(),
        );
    }
    compare::<17, 0>();
    compare::<0, 17>();
    compare::<17, 17>();
}

#[test]
fn restore_and_scratch_reuse_replace_discarded_heads_and_covered_observations() {
    let db = B::init([0, 1, 2, 3, 4]);
    let mut scratch = B::scratch::<1, 2>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(2), Ok(2));
    tx.write(1, 8).unwrap();
    let mut saved = [0];
    assert_eq!(tx.save_writes(&mut saved), Some(1));
    tx.write(2, 9).unwrap();
    assert!(tx.restore_writes(&saved));
    tx.write(4, 7).unwrap();
    tx.commit().unwrap();
    assert_eq!(versions(&db), [0, 2, 0, 2, 0]);
    assert_eq!(values(&db), [0, 8, 2, 3, 7]);

    // The first observation was covered by CAS in the previous attempt.
    // This time a different group must be checked during final validation.
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(0));
    tx.write(4, 6).unwrap();
    update(&db, &[(0, 5)]).unwrap();
    assert_eq!(tx.commit(), Err(VALIDATION));
    assert_eq!(versions(&db), [2, 2, 0, 2, 0]);
    assert_eq!(values(&db), [5, 8, 2, 3, 7]);

    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.write(0, 9).unwrap();
    tx.commit().unwrap();
    assert_eq!(versions(&db), [4, 2, 0, 2, 0]);
    assert_eq!(B::into_values(db), [9, 8, 2, 3, 7]);
}

#[cfg(feature = "test-hooks")]
#[test]
fn head_inspection_reports_effective_mapping_and_rejects_invalid_slots() {
    let db = B::init([3; 4]);
    assert_eq!(db.version_head(0), Some(0));
    assert_eq!(db.version_head(2), Some(1));
    assert_eq!(db.version_head(3), Some(3));
    assert_eq!(db.version_head(4), None);
    assert_eq!(db.version_head(usize::MAX), None);
    assert_eq!(B::init([]).version_head(0), None);
}

#[test]
fn direct_prefix_validates_each_group_after_the_value_without_scanning_prior_groups() {
    let db = B::init([42; 21]);
    let mut scratch = B::scratch::<16, 0>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    let slots: [usize; 16] = core::array::from_fn(|i| i + 5);
    tx.prefetch_reads(&slots);
    assert_eq!(tx.read_count(), 0);
    assert_eq!(tx.read_slot(0), None);
    for slot in slots {
        assert_eq!(tx.read(slot), Ok(42));
    }
    tx.commit().unwrap();
    let counts = B::take_counters(&mut scratch).unwrap();
    assert_eq!(counts.validations, Some(0));
    assert_eq!(counts.scanned_entries, Some(0));
}

#[test]
fn pending_repeat_and_sibling_hints_compact_the_two_prefixes_independently() {
    let db = B::init([10, 11, 12, 13, 14, 15, 16]);
    let mut scratch = B::scratch::<6, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[usize::MAX, 0, 1, 1, 2, 4, 5]);
    tx.write(0, 20).unwrap();
    assert_eq!(tx.read(0), Ok(20));
    assert_eq!(tx.read(1), Ok(11));
    assert_eq!(tx.read(1), Ok(11));
    assert_eq!(tx.read(2), Ok(12));
    assert_eq!(tx.read(4), Ok(14));
    assert_eq!((tx.read_count(), tx.group_len), (3, 2));
    assert_eq!(tx.read_slot(3), None);
    // The limit applies to the input prefix, including the invalid slot.
    assert_eq!(tx.read(5), Ok(15));
    assert_eq!(tx.read(3), Ok(13));
    assert_eq!(tx.read(6), Ok(16));
    assert_eq!(tx.read_count(), 6);
    for (index, slot) in [1, 2, 4, 5, 3, 6].into_iter().enumerate() {
        assert_eq!(tx.read_slot(index), Some(slot));
    }
    tx.commit().unwrap();
    // Two unhinted groups and a final pass.
    assert_eq!(B::take_counters(&mut scratch).unwrap().validations, Some(3));
    assert_eq!(B::into_values(db), [20, 11, 12, 13, 14, 15, 16]);
}

#[test]
fn mismatch_even_within_a_group_discards_the_remaining_old_samples() {
    let db = B::init([1; 5]);
    let mut scratch = B::scratch::<4, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[1, 1, 3, 0]);
    assert_eq!(tx.read(1), Ok(1));
    // This unexpected sibling fills a logical slot but adds no group.
    assert_eq!(tx.read(2), Ok(1));
    update(&db, &[(3, 8), (0, 9)]).unwrap();
    assert_eq!(tx.read(3), Ok(8));
    assert_eq!(tx.read(0), Ok(9));
    tx.commit().unwrap();
    assert_eq!(B::take_counters(&mut scratch).unwrap().validations, Some(2));

    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 1]);
    update(&db, &[(0, 21), (1, 22)]).unwrap();
    assert_eq!(tx.read(1), Ok(22));
    assert_eq!(tx.read(0), Ok(21));
    tx.commit().unwrap();
}

#[test]
fn late_prefetch_cannot_replace_an_observation_or_extend_a_stale_snapshot() {
    for hints in [&[1, 1][..], &[1, 2], &[1, 3], &[1]] {
        let db = B::init([0, 60, 40, 40]);
        let mut scratch = B::scratch::<2, 1>();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        tx.prefetch_reads(hints);
        assert_eq!(tx.read(1), Ok(60));
        tx.write(0, 5).unwrap();
        update(&db, &[(1, 30), (2, 70), (3, 70)]).unwrap();
        let second = hints.get(1).copied().unwrap_or(3);
        tx.prefetch_reads(&[second]);
        assert_eq!(tx.read(second), Err(READ));
        assert_eq!(tx.read_count(), 1);
        tx.abort();
        let mut retry = B::begin(&db, &mut scratch).unwrap();
        retry.prefetch_reads(&[1, 2]);
        assert_eq!(retry.read(1), Ok(30));
        assert_eq!(retry.read(2), Ok(70));
        retry.commit().unwrap();
        assert_eq!(B::into_values(db), [0, 30, 70, 70]);
    }
}

#[test]
fn busy_hints_only_affect_consumed_shared_reads_and_never_use_capacity() {
    let db = B::init([1; 3]);
    let mut holder = B::scratch::<0, 1>();
    let mut lock = B::begin(&db, &mut holder).unwrap();
    lock.write(1, 8).unwrap();
    lock.prepare().unwrap();

    let mut scratch = B::scratch::<2, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 2]);
    assert_eq!(tx.read(0), Ok(1));
    tx.commit().unwrap();

    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[2, 0]);
    tx.write(2, 5).unwrap();
    assert_eq!(tx.read(2), Ok(5));
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read_count(), 1);
    tx.abort();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[0]);
    tx.prefetch_reads(&[2]);
    drop(lock);
    // A sampled odd version is never a valid observation, even when the
    // writer has since rolled back to the original even version.
    assert_eq!(tx.read(2), Err(READ));
    assert_eq!(tx.read_count(), 0);
    tx.abort();
    assert_eq!(B::last_conflict_slot(&scratch), Some(1));

    let mut empty = B::scratch::<0, 0>();
    let mut tx = B::begin(&db, &mut empty).unwrap();
    tx.prefetch_reads(&[1, usize::MAX]);
    assert_eq!(tx.read(1), Err(Fault::ReadFull));
    tx.abort();
    assert_eq!(B::into_values(db), [1; 3]);
}

#[test]
fn a_writer_between_hint_samples_prevents_observing_the_old_prefix() {
    static DB: LazyLock<Store<5, Pairs>> = LazyLock::new(|| B::init([0, 60, 40, 40, 0]));
    struct Race;
    impl Observer for Race {
        fn step(step: Step) {
            if step == Step::Load64(0) {
                let _ = update(&DB, &[(1, 30), (2, 70), (3, 70)]);
            }
        }
    }
    type T = Engine<Race, Pairs, Counts, index::Selected<true>>;
    let mut scratch = T::scratch::<3, 0>();
    let mut tx = T::begin(&DB, &mut scratch).unwrap();
    tx.prefetch_reads(&[1, 2, 3]);
    assert_eq!(tx.read(1), Err(READ));
    assert_eq!(tx.read_count(), 0);
    tx.abort();
    assert_eq!(versions(&DB), [0, 2, 0, 2, 0]);
    assert_eq!(T::last_conflict_slot(&scratch), Some(1));
}

#[test]
fn hinted_sibling_uses_the_original_observation_when_its_own_hint_was_busy() {
    use core::sync::atomic::AtomicBool;
    static DB: LazyLock<Store<5, Pairs>> = LazyLock::new(|| B::init([1; 5]));
    static STARTED: AtomicBool = AtomicBool::new(false);
    struct Race;
    impl Observer for Race {
        fn step(step: Step) {
            // Simulate another writer acquiring the group between samples
            // and rolling back without publishing before the first value.
            match step {
                Step::Load64(0) if !STARTED.swap(true, SeqCst) => {
                    DB.cells[1].version.store(1, SeqCst)
                }
                Step::Load64(1) => DB.cells[1].version.store(0, SeqCst),
                _ => {}
            }
        }
    }
    type T = Engine<Race, Pairs, Counts, index::Selected<true>>;
    let mut scratch = T::scratch::<2, 1>();
    let mut tx = T::begin(&DB, &mut scratch).unwrap();
    tx.prefetch_reads(&[1, 2]);
    assert_eq!(tx.read(1), Ok(1));
    assert_eq!(tx.read(2), Ok(1));
    tx.write(2, 7).unwrap();
    tx.commit().unwrap();
    assert_eq!(versions(&DB), [0, 2, 0, 0, 0]);
    assert_eq!(values(&DB), [1, 1, 7, 1, 1]);
}

#[test]
fn colliding_hints_retain_independent_versions_and_exact_log_limits() {
    let db = B::init([2; 129]);
    db.cells[64].version.store(4, SeqCst);
    let mut scratch = B::scratch::<2, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 64, 128]);
    assert_eq!(tx.read(0), Ok(2));
    assert_eq!(tx.read(64), Ok(2));
    assert_eq!(tx.read(0), Ok(2));
    assert_eq!(tx.read(128), Err(Fault::ReadFull));
    tx.abort();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 64]);
    assert_eq!(tx.read(0), Ok(2));
    update(&db, &[(64, 3)]).unwrap();
    assert_eq!(tx.read(64), Err(READ));
    tx.abort();
    assert_eq!(B::last_conflict_slot(&scratch), Some(64));
    assert_eq!(versions(&db)[64], 6);
}

mod segmented {
    use super::*;

    // Prefix 0 is the table generation and slots 1 and 2 share a lock.
    // Each segment has one node. Only its two payload words share a lock.
    struct Nodes;
    impl VersionGroups for Nodes {
        const FIXED: &'static [(usize, usize)] = &[(2, 1)];
        const NODE_HEADS: &'static [usize] = &[0, 1, 2, 2, 4];
    }

    type T = GroupedSsStmWithCountersFor<Nodes, true>;
    struct Pages<'a>(&'a [[Cell; 5]]);
    impl SegmentGuard<Cell> for Pages<'_> {
        type Cell<'a>
            = &'a Cell
        where
            Self: 'a;
        fn cell(&self, offset: usize) -> Option<&Cell> {
            self.0.get(offset / 5)?.get(offset % 5)
        }
    }

    fn image(page: &[Cell; 5]) -> [(u32, u64); 5] {
        page.each_ref()
            .map(|c| (c.value.load(SeqCst), c.version.load(SeqCst)))
    }

    #[test]
    fn one_lock_per_node_payload_and_fixed_group_preserves_logical_branch_entries() {
        let db = T::init([1, 2, 3]);
        let pages = [[4, 5, 6, 7, 8], [9, 10, 11, 12, 13]].map(|p| p.map(T::init_cell));
        let mut scratch = T::scratch::<6, 6>();
        let mut tx = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
        for slot in [1, 2, 5, 6, 10, 11] {
            assert_eq!(tx.read(slot), Ok(slot as u32 + 1));
        }
        assert_eq!(tx.read(0), Err(Fault::ReadFull));
        tx.abort();

        let mut tx = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
        tx.write(11, 99).unwrap();
        let mut saved = [0];
        assert_eq!(tx.save_writes(&mut saved), Some(1));
        tx.write(11, 88).unwrap();
        tx.write(3, 77).unwrap();
        assert_eq!(tx.read(10), Ok(11));
        assert!(tx.restore_writes(&saved));
        assert_eq!(tx.read(11), Ok(99));
        assert_eq!(tx.read(3), Ok(4));
        for slot in [2, 1, 6, 5] {
            tx.write(slot, slot as u32 + 10).unwrap();
        }
        assert_eq!((tx.read_count(), tx.write_count()), (2, 5));
        assert_eq!(tx.read_slot(0), Some(10));
        assert_eq!(tx.write_slot(0), Some(11));
        assert_eq!(tx.write_slot(1), Some(2));
        tx.commit().unwrap();
        let counts = T::take_counters(&mut scratch).unwrap();
        assert_eq!(counts.cas_attempts, Some(3));
        assert_eq!(counts.validations, Some(3 + 2 + 1));
        assert_eq!(versions(&db), [0, 2, 0]);
        assert_eq!(values(&db), [1, 11, 12]);
        assert_eq!(image(&pages[0]), [(4, 0), (5, 0), (15, 2), (16, 0), (8, 0)]);
        assert_eq!(
            image(&pages[1]),
            [(9, 0), (10, 0), (11, 2), (99, 0), (13, 0)]
        );
    }

    #[test]
    fn reuse_head_pins_only_when_every_lock_has_a_matching_write() {
        struct Counting<'a>(&'a [Cell], &'a core::cell::Cell<usize>);
        impl SegmentGuard<Cell> for Counting<'_> {
            type Cell<'a>
                = &'a Cell
            where
                Self: 'a;
            fn cell(&self, offset: usize) -> Option<&Cell> {
                self.1.set(self.1.get() + 1);
                self.0.get(offset)
            }
        }

        let db = T::init([0; 3]);
        let cells = [0; 20].map(T::init_cell);
        let calls = core::cell::Cell::new(0);
        let mut scratch = T::scratch::<1, 24>();
        // Write the sibling before its head and reverse the two nodes.
        // The head read also forces a non-blind CAS in the middle group.
        let mut tx = T::begin_with_segments(&db, &mut scratch, Counting(&cells, &calls)).unwrap();
        tx.write(11, 100).unwrap();
        tx.write(10, 101).unwrap();
        tx.write(6, 102).unwrap();
        tx.write(5, 103).unwrap();
        tx.write(5, 104).unwrap();
        assert_eq!(tx.read(7), Ok(0));
        tx.write(7, 105).unwrap();
        calls.set(0);
        tx.commit().unwrap();
        // Three acquisitions and five pins. There are no extra head pins.
        assert_eq!(calls.get(), 3 + 5);
        assert_eq!(cells[2].value.load(SeqCst), 104);
        assert_eq!(cells[3].value.load(SeqCst), 102);
        assert_eq!(cells[7].value.load(SeqCst), 101);
        assert_eq!(cells[8].value.load(SeqCst), 100);
        for i in [2, 4, 7] {
            assert_eq!(cells[i].version.load(SeqCst), 2);
        }
        // Discard one head after saving the sibling. Stale indices from
        // the preceding commit and from this branch must not be used.
        let mut tx = T::begin_with_segments(&db, &mut scratch, Counting(&cells, &calls)).unwrap();
        tx.write(6, 111).unwrap();
        let mut saved = [0];
        assert_eq!(tx.save_writes(&mut saved), Some(1));
        tx.write(5, 222).unwrap();
        assert!(tx.restore_writes(&saved));
        tx.write(10, 333).unwrap();
        calls.set(0);
        tx.commit().unwrap();
        // Two acquisitions, two value pins, two independent release pins.
        assert_eq!(calls.get(), 2 + 2 + 2);
        assert_eq!(cells[2].value.load(SeqCst), 104);
        assert_eq!(cells[3].value.load(SeqCst), 111);
        assert_eq!(cells[7].value.load(SeqCst), 333);
        assert_eq!(cells[2].version.load(SeqCst), 4);
        assert_eq!(cells[3].version.load(SeqCst), 0);
        assert_eq!(cells[7].version.load(SeqCst), 4);
    }

    #[test]
    fn mapped_publication_uses_all_pins_on_both_sides_of_the_short_log_limit() {
        let db = T::init([0; 3]);
        let pages = core::array::from_fn::<_, 5, _>(|_| [0; 5].map(T::init_cell));
        let mut scratch = T::scratch::<0, 25>();
        for n in [16, 17, 25] {
            let mut tx = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
            for i in (0..n).rev() {
                tx.write(3 + i, (100 * n + i) as u32).unwrap();
            }
            tx.commit().unwrap();
            for (i, cell) in pages.iter().flatten().take(n).enumerate() {
                assert_eq!(cell.value.load(SeqCst), (100 * n + i) as u32);
                let count = [16, 17, 25].iter().filter(|&&m| m <= n && i < m).count();
                let version = if i % 5 == 3 { 0 } else { 2 * count as u64 };
                assert_eq!(cell.version.load(SeqCst), version);
            }
        }
    }

    #[test]
    fn short_table_rejects_values_even_when_the_head_is_present() {
        let db = T::init([1, 2, 3]);
        let page = [4, 5, 6, 7, 8].map(T::init_cell);
        let mut scratch = T::scratch::<3, 3>();
        struct Prefix<'a>(&'a [Cell]);
        impl SegmentGuard<Cell> for Prefix<'_> {
            type Cell<'a>
                = &'a Cell
            where
                Self: 'a;
            fn cell(&self, offset: usize) -> Option<&Cell> {
                self.0.get(offset)
            }
        }
        for slot in [6, usize::MAX] {
            let mut tx = T::begin_with_segments(&db, &mut scratch, Prefix(&page[..3])).unwrap();
            tx.prefetch_reads(&[slot, 5]);
            assert_eq!(tx.read(5), Ok(6));
            tx.write(2, 55).unwrap();
            assert_eq!(tx.read(slot), Err(Fault::OutOfBounds));
            tx.abort();
        }
        let mut tx = T::begin_with_segments(&db, &mut scratch, Prefix(&page[..3])).unwrap();
        tx.write(3, 99).unwrap();
        assert_eq!(tx.write(6, 55), Err(Fault::OutOfBounds));
        tx.abort();
        assert_eq!(values(&db), [1, 2, 3]);
        let mut tx = T::begin_with_segments(&db, &mut scratch, Prefix(&page)).unwrap();
        assert_eq!(tx.read(3), Ok(4));
        tx.write(6, 55).unwrap();
        tx.commit().unwrap();
        assert_eq!(image(&page)[2..4], [(6, 2), (55, 0)]);
    }

    #[test]
    fn a_stale_table_generation_invalidates_both_reads_and_updates() {
        let db = T::init([1, 2, 3]);
        let pages = [[5; 5].map(T::init_cell), [6; 5].map(T::init_cell)];
        let mut scratch = T::scratch::<3, 2>();
        let mut tx = T::begin_with_segments(&db, &mut scratch, Pages(&pages[..1])).unwrap();
        assert_eq!(tx.read(0), Ok(1));
        update(&db, &[(0, 2)]).unwrap();
        assert_eq!(tx.read(6), Err(READ));
        tx.abort();
        assert_eq!(T::last_conflict_slot(&scratch), Some(0));
        let mut tx = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
        assert_eq!(tx.read(0), Ok(2));
        tx.write(2, 55).unwrap();
        tx.write(11, 66).unwrap();
        update(&db, &[(0, 3)]).unwrap();
        assert_eq!(tx.commit(), Err(VALIDATION));
        assert_eq!(T::last_conflict_slot(&scratch), Some(0));
        assert_eq!(values(&db), [3, 2, 3]);
        assert_eq!(versions(&db), [4, 0, 0]);
        assert_eq!(image(&pages[1]), [(6, 0); 5]);
    }

    #[test]
    fn grouped_reads_do_not_mix_snapshots_across_the_prefix_or_segments() {
        for (first, next) in [(1, 6), (6, 2), (5, 6), (6, 11)] {
            for hinted in [true, false] {
                let db = T::init([1; 3]);
                let pages = [[1; 5].map(T::init_cell), [1; 5].map(T::init_cell)];
                let mut scratch = T::scratch::<2, 0>();
                let mut reader = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
                if hinted {
                    reader.prefetch_reads(&[first, next]);
                }
                assert_eq!(reader.read(first), Ok(1));
                let mut other = T::scratch::<0, 6>();
                let mut writer = T::begin_with_segments(&db, &mut other, Pages(&pages)).unwrap();
                for slot in [1, 2, 5, 6, 10, 11] {
                    writer.write(slot, 2).unwrap();
                }
                writer.commit().unwrap();
                assert_eq!(reader.read(next), Err(READ));
                assert_eq!(reader.read_count(), 1);
                reader.abort();
                let mut retry = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
                assert_eq!(retry.read(first), Ok(2));
                assert_eq!(retry.read(next), Ok(2));
                retry.commit().unwrap();
            }
        }
    }

    #[test]
    fn sibling_conflict_after_two_locks_restores_both_and_reuses_scratch() {
        let db = T::init([1; 3]);
        let pages = [[2; 5].map(T::init_cell), [3; 5].map(T::init_cell)];
        let mut scratch = T::scratch::<1, 3>();
        let mut tx = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
        for slot in [11, 6, 2] {
            tx.write(slot, 4).unwrap();
        }
        assert_eq!(tx.read(10), Ok(3));
        let mut other = T::scratch::<0, 1>();
        let mut writer = T::begin_with_segments(&db, &mut other, Pages(&pages)).unwrap();
        writer.write(10, 42).unwrap();
        writer.commit().unwrap();
        assert_eq!(tx.commit(), Err(LOCK));
        assert_eq!(T::last_conflict_slot(&scratch), Some(10));
        assert_eq!(
            T::take_counters(&mut scratch).unwrap().cas_attempts,
            Some(3)
        );
        assert_eq!(versions(&db), [0; 3]);
        assert_eq!(values(&db), [1; 3]);
        assert_eq!(image(&pages[0]), [(2, 0); 5]);
        assert_eq!(image(&pages[1]), [(3, 0), (3, 0), (42, 2), (3, 0), (3, 0)]);
        let mut tx = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
        tx.write(11, 9).unwrap();
        tx.commit().unwrap();
        assert_eq!(image(&pages[1])[2..4], [(42, 4), (9, 0)]);
    }

    #[test]
    fn exhausted_head_rolls_back_and_rebase_checks_unused_words_before_reset() {
        let mut db = T::init([1; 3]);
        let mut pages = [[2; 5].map(T::init_cell), [3; 5].map(T::init_cell)];
        pages[1][2].version.store(u64::MAX - 1, SeqCst);
        pages[0][2].version.store(2, SeqCst);
        db.cells[1].version.store(4, SeqCst);
        let mut scratch = T::scratch::<0, 3>();
        let mut tx = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
        for slot in [2, 6, 11] {
            tx.write(slot, 9).unwrap();
        }
        assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        assert_eq!(versions(&db), [0, 4, 0]);
        assert_eq!(values(&db), [1; 3]);
        assert_eq!(image(&pages[0])[2..4], [(2, 2), (2, 0)]);
        assert_eq!(image(&pages[1])[2..4], [(3, u64::MAX - 1), (3, 0)]);
        assert_eq!(
            T::check_segment(&pages[0], true),
            Err(RebaseError::Mismatch)
        );
        pages[1][3].version.store(1, SeqCst);
        assert_eq!(T::check_segment(&pages[1], false), Err(RebaseError::Locked));
        pages[1][3].version.store(0, SeqCst);
        for page in &pages {
            T::check_segment(page, false).unwrap();
        }
        T::rebase(&mut db).unwrap();
        for page in &mut pages {
            T::reset_segment(page);
            T::check_segment(page, true).unwrap();
        }
        let mut tx = T::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
        for slot in [2, 6, 11] {
            tx.write(slot, 9).unwrap();
        }
        tx.commit().unwrap();
        assert_eq!(versions(&db), [0, 2, 0]);
        assert_eq!(image(&pages[0])[2..4], [(2, 2), (9, 0)]);
        assert_eq!(image(&pages[1])[2..4], [(3, 2), (9, 0)]);
    }

    #[test]
    fn invalid_node_entries_are_local_identity_and_chains_are_not_followed() {
        struct Bad;
        impl VersionGroups for Bad {
            const NODE_HEADS: &'static [usize] = &[usize::MAX, 2, 1, 2, 0];
        }
        type U = GroupedSsStm<Bad>;
        let db = U::init([0; 3]);
        let pages = [[1; 5].map(U::init_cell), [2; 5].map(U::init_cell)];
        let mut scratch = U::scratch::<0, 5>();
        let mut tx = U::begin_with_segments(&db, &mut scratch, Pages(&pages)).unwrap();
        for slot in 8..13 {
            tx.write(slot, 3).unwrap();
        }
        tx.commit().unwrap();
        assert_eq!(image(&pages[0]), [(1, 0); 5]);
        assert_eq!(image(&pages[1]), [(3, 2), (3, 2), (3, 2), (3, 0), (3, 0)]);
    }
}

#[test]
fn only_the_long_grouped_profile_allocates_index_storage() {
    type Short = GroupedSsStmFor<Pairs, false>;
    type Long = GroupedSsStmFor<Pairs, true>;
    let base = size_of::<<GroupedSsStm<Pairs> as Backend>::Scratch<256, 4>>();
    let tables = usize::from(cfg!(feature = "ss-index-slot"))
        + usize::from(cfg!(feature = "ss-index-group"));
    let bytes = if cfg!(feature = "ss-index") {
        1024
    } else {
        512
    };
    assert_eq!(size_of::<<Short as Backend>::Scratch<256, 4>>(), base);
    assert_eq!(
        size_of::<<Long as Backend>::Scratch<256, 4>>(),
        base + tables * bytes
    );
    assert_eq!(
        size_of::<<Long as Backend>::Store<32>>(),
        size_of::<<Short as Backend>::Store<32>>()
    );
    assert_eq!(Long::scan_details(&Long::scratch::<0, 0>()), None);
}

#[test]
fn grouped_index_requires_both_read_capacity_and_room_for_the_full_hint_tables() {
    let enabled = cfg!(any(feature = "ss-index-slot", feature = "ss-index-group"));
    for (reads, writes) in [(853, 0), (255, 512), (255, usize::MAX), (256, 447)] {
        assert!(!crate::ss_use_index(reads, writes));
    }
    for (reads, writes) in [
        (854, 0),
        (256, 512),
        (256, 448),
        (usize::MAX, 0),
        (256, usize::MAX),
        (usize::MAX / 24, 1),
    ] {
        assert_eq!(crate::ss_use_index(reads, writes), enabled);
    }
}

#[cfg(target_pointer_width = "64")]
#[test]
fn grouped_log_sizes_match_the_index_selection_profile() {
    assert_eq!(size_of::<usize>() + size_of::<Observation>(), 24);
    assert_eq!(size_of::<Write>() + size_of::<Lock>(), 32);
    type Selected = GroupedSsStmFor<Pairs, { crate::ss_use_index(256, 448) }>;
    let base = size_of::<<GroupedSsStm<Pairs> as Backend>::Scratch<256, 448>>();
    let selected = size_of::<<Selected as Backend>::Scratch<256, 448>>();
    assert_eq!(
        base - size_of::<<GroupedSsStm<Pairs> as Backend>::Scratch<0, 0>>(),
        20_480
    );
    assert!((selected - base) * 10 <= 20_480);
}

#[test]
fn index_covers_only_consumed_reads_and_survives_branch_restore_until_next_attempt() {
    let db = B::init([10, 11, 12, 13, 14]);
    let mut scratch = B::scratch::<2, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[1, 3]);
    assert_eq!(tx.read(1), Ok(11));
    tx.write(2, 42).unwrap();
    assert_eq!(tx.read(2), Ok(42));
    assert!(tx.restore_writes(&[]));
    assert_eq!(tx.read(1), Ok(11));
    assert_eq!(tx.read(3), Ok(13));
    assert_eq!(tx.read(2), Err(Fault::ReadFull));
    tx.abort();
    assert_eq!(values(&db), [10, 11, 12, 13, 14]);
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.slot.calls, d.slot_hits, d.slot_first), (4, 1, 3));
    assert_eq!((d.group.calls, d.group_hits, d.group_first), (3, 1, 2));
    assert_eq!((d.slot_collisions, d.group_collisions), (0, 0));
    assert_eq!(
        d.slot_filtered,
        3 * u64::from(cfg!(feature = "ss-index-slot"))
    );
    assert_eq!(
        d.group_filtered,
        2 * u64::from(cfg!(feature = "ss-index-group"))
    );
    assert_eq!(d.slot_hints, u64::from(cfg!(feature = "ss-index")));
    assert_eq!(d.group_hints, u64::from(cfg!(feature = "ss-index")));
    assert_eq!(
        B::take_counters(&mut scratch).unwrap().scanned_entries,
        Some(d.scanned_entries())
    );
    assert_eq!(B::scan_details(&scratch), Some(Default::default()));

    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(11));
    assert_eq!(tx.read(2), Ok(12));
    tx.write(1, 21).unwrap();
    tx.write(1, 22).unwrap();
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!(
        (d.slot_hits, d.slot_collisions, d.group_collisions),
        (0, 0, 0)
    );
    assert_eq!((d.slot_first, d.group_first, d.group_hits), (2, 1, 1));
    assert_eq!((d.link.calls, d.link.entries), (1, 1));
    assert_eq!((d.pending.calls, d.pending.entries), (4, 1));
    assert_eq!((d.revalidate.calls, d.finalize.calls), (1, 1));
    let totals = B::take_counters(&mut scratch).unwrap();
    assert_eq!(totals.scanned_entries, Some(d.scanned_entries()));
    assert_eq!(totals.cas_attempts, Some(1));
    assert_eq!(B::into_values(db), [10, 22, 12, 13, 14]);
}

#[test]
fn long_indexed_reads_and_revisits_preserve_group_validation_and_cas_counts() {
    type T = GroupedSsStmWithCountersFor<Identity, true>;
    let db = T::init(core::array::from_fn::<_, 256, _>(|i| i as u32));
    let mut scratch = T::scratch::<256, 4>();
    for write in [false, true] {
        let mut tx = T::begin(&db, &mut scratch).unwrap();
        for i in (0..256).chain((0..256).rev()) {
            assert_eq!(tx.read(i), Ok(i as u32));
        }
        if write {
            for i in [194, 65, 1, 129] {
                tx.write(i, 15).unwrap();
            }
        }
        tx.commit().unwrap();
        let d = T::scan_details(&scratch).unwrap();
        assert_eq!(
            (d.slot_first, d.slot_hits, d.group_first, d.group_hits),
            (256, 256, 256, 256)
        );
        assert_eq!(d.revalidate.entries, 256 * 255 / 2);
        assert_eq!(d.finalize.entries, 256 * u64::from(write));
        for (enabled, collisions, filtered, hints) in [
            (
                cfg!(feature = "ss-index-slot"),
                d.slot_collisions,
                d.slot_filtered,
                d.slot_hints,
            ),
            (
                cfg!(feature = "ss-index-group"),
                d.group_collisions,
                d.group_filtered,
                d.group_hints,
            ),
        ] {
            if enabled {
                assert_eq!(collisions + filtered, 256);
                assert!(filtered > 64);
            } else {
                assert_eq!((collisions, filtered), (192, 0));
            }
            assert_eq!(hints > 0, cfg!(feature = "ss-index"));
        }
        let totals = T::take_counters(&mut scratch).unwrap();
        assert_eq!(totals.scanned_entries, Some(d.scanned_entries()));
        assert_eq!(totals.validations, Some(256 + u64::from(write)));
        assert_eq!(totals.cas_attempts, Some(4 * u64::from(write)));
    }
    assert_eq!(
        T::into_values(db),
        core::array::from_fn(|i| match i {
            194 | 65 | 1 | 129 => 15,
            _ => i as u32,
        })
    );
}
