use super::*;
use crate::atomic::Step;
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::ConflictReason::*;

fn state<const R: usize, const W: usize, D>(
    store: &Store<2>,
    scratch: &Scratch<R, W, D>,
    clock: Version,
    values: [u32; 2],
    locks: [Version; 2],
) {
    assert_eq!(store.clock.load(SeqCst), clock);
    assert_eq!(store.cells.each_ref().map(|c| c.value.load(SeqCst)), values);
    assert_eq!(store.cells.each_ref().map(|c| c.lock.load(SeqCst)), locks);
    assert!(scratch.log.reads().is_empty());
    assert!(scratch.log.writes().is_empty());
}

fn counts(cas: u64, validations: u64, scans: u64) -> Option<Counters> {
    Some(Counters {
        cas_attempts: Some(cas),
        validations: Some(validations),
        scanned_entries: Some(scans),
    })
}

fn update(store: &Store<2>, slot: usize, value: u32) -> Result<(), Fault> {
    let mut scratch = Tl2::scratch::<0, 1>();
    let mut tx = Tl2::begin(store, &mut scratch)?;
    tx.write(slot, value)?;
    tx.commit()
}

#[test]
fn actual_offsets_include_both_private_words() {
    let store = Tl2::init([0; 32]);
    let base = core::ptr::from_ref(&store).addr();
    for (slot, cell) in store.cells.iter().enumerate() {
        let value = core::ptr::from_ref(&cell.value).addr() - base;
        let lock = core::ptr::from_ref(&cell.lock).addr() - base;
        assert_eq!(Tl2::cell_offsets::<32>(slot), Some((value, Some(lock))));
    }
    assert_eq!(Tl2::cell_offsets::<32>(32), None);
    assert_eq!(Tl2::cell_offsets::<32>(usize::MAX), None);
}

#[test]
fn lock_order_and_publication_cover_exactly_the_distinct_slots() {
    use super::version::{Cas, Load, Store};
    use Step::Store as StoreValue;
    const EXPECTED: &[Step] = &[
        Load(1),
        Load(2),
        Cas(Ok(2)),
        Load(0),
        Cas(Ok(0)),
        Load(1),
        Cas(Ok(1)),
        StoreValue(20),
        StoreValue(21),
        Store(4),
        Store(4),
    ];
    static INDEX: AtomicU32 = AtomicU32::new(0);
    static ERRORS: AtomicU32 = AtomicU32::new(0);
    struct Trace;
    impl Observer for Trace {
        fn step(step: Step) {
            let i = INDEX.fetch_add(1, SeqCst);
            if EXPECTED.get(i as usize) != Some(&step) {
                ERRORS.fetch_add(1, SeqCst);
            }
        }
    }

    assert_eq!(
        Tl2::ID,
        if Version::BITS == 64 {
            "tl2-bounded-64"
        } else {
            "tl2-bounded"
        }
    );
    assert_eq!(Bounded::<Trace, ()>::ID, Tl2::ID);
    let store = Tl2::init([10, 11]);
    update(&store, 0, 12).unwrap();
    let mut scratch = Tl2::scratch::<0, 2>();
    let mut tx = Bounded::<Trace, ()>::begin(&store, &mut scratch).unwrap();
    tx.write(1, 99).unwrap();
    tx.write(0, 20).unwrap();
    tx.write(1, 21).unwrap();
    assert_eq!(tx.read(1), Ok(21));
    tx.commit().unwrap();
    assert_eq!(INDEX.load(SeqCst) as usize, EXPECTED.len());
    assert_eq!(ERRORS.load(SeqCst), 0);
    state(&store, &scratch, 2, [20, 21], [4, 4]);
    assert_eq!(Tl2::take_counters(&mut scratch), None);
}

#[test]
fn intervening_commits_at_read_lock_clock_and_validation_boundaries() {
    static STORE: Store<2> = Store {
        clock: AtomicVersion::new(0),
        cells: [const {
            Cell {
                value: AtomicU32::new(0),
                lock: AtomicVersion::new(0),
            }
        }; 2],
    };
    static STEP: AtomicU32 = AtomicU32::new(0);
    struct Rival<const AT: u32, const SLOT: usize, const VALUE: u32>;
    impl<const AT: u32, const SLOT: usize, const VALUE: u32> Observer for Rival<AT, SLOT, VALUE> {
        fn step(_: Step) {
            if STEP.fetch_add(1, SeqCst).wrapping_add(1) == AT {
                // Check the rival's effects outside the observer.
                let _ = update(&STORE, SLOT, VALUE);
            }
        }
    }
    let mut scratch = Tl2WithCounters::scratch::<1, 2>();

    // The rival commits immediately after the candidate load.
    let mut tx = Bounded::<Rival<3, 0, 1>, Counts>::begin(&STORE, &mut scratch).unwrap();
    tx.write(1, 99).unwrap();
    assert_eq!(tx.read(0), Err(Fault::Conflict(Read)));
    tx.abort();
    state(&STORE, &scratch, 1, [1, 0], [2, 0]);
    assert_eq!(
        Tl2WithCounters::take_counters(&mut scratch),
        counts(0, 0, 1)
    );

    // A change between the second lock load and CAS must restore only
    // our first lock and leave the rival's version intact.
    STEP.store(0, SeqCst);
    let mut tx = Bounded::<Rival<4, 1, 2>, Counts>::begin(&STORE, &mut scratch).unwrap();
    tx.write(1, 99).unwrap();
    tx.write(0, 99).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    state(&STORE, &scratch, 2, [1, 2], [2, 4]);
    #[cfg(feature = "clock-cas")]
    assert_eq!(
        scratch.counts.specialization().unwrap().clock_cas_attempts,
        0
    );
    assert_eq!(
        Tl2WithCounters::take_counters(&mut scratch),
        counts(2, 0, 1)
    );

    // The disjoint writer wins between the clock load and CAS.
    STEP.store(0, SeqCst);
    let mut tx = Bounded::<Rival<4, 1, 3>, Counts>::begin(&STORE, &mut scratch).unwrap();
    tx.write(0, 99).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(ClockReservation)));
    state(&STORE, &scratch, 3, [1, 3], [2, 6]);
    #[cfg(feature = "clock-cas")]
    assert_eq!(
        scratch.counts.specialization().unwrap().clock_cas_attempts,
        1
    );
    assert_eq!(
        Tl2WithCounters::take_counters(&mut scratch),
        counts(2, 0, 0)
    );

    // The rival changes a read-only slot just after successful reservation.
    STEP.store(0, SeqCst);
    let mut tx = Bounded::<Rival<8, 1, 4>, Counts>::begin(&STORE, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(3));
    tx.write(0, 99).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    state(&STORE, &scratch, 5, [1, 4], [2, 10]);
    #[cfg(feature = "clock-cas")]
    assert_eq!(
        scratch.counts.specialization().unwrap().clock_cas_attempts,
        1
    );
    assert_eq!(
        Tl2WithCounters::take_counters(&mut scratch),
        counts(2, 1, 1)
    );

    let mut tx = Tl2WithCounters::begin(&STORE, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(1));
    tx.write(0, 5).unwrap();
    tx.commit().unwrap();
    state(&STORE, &scratch, 6, [5, 4], [12, 10]);
}

#[test]
fn stale_self_lock_restores_all_versions_but_keeps_the_reservation() {
    let store = Tl2::init([10, 20]);
    update(&store, 0, 11).unwrap();
    let mut scratch = Tl2::scratch::<1, 2>();
    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    // Even an intervening write of the same value changes the version.
    update(&store, 1, 20).unwrap();
    tx.write(1, 21).unwrap();
    tx.write(0, 10).unwrap();
    assert_eq!(tx.read(1), Ok(21));
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    state(&store, &scratch, 3, [11, 20], [2, 4]);

    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    tx.write(1, 21).unwrap();
    tx.write(0, 10).unwrap();
    tx.commit().unwrap();
    state(&store, &scratch, 4, [10, 21], [8, 8]);
}

#[test]
fn a_busy_foreign_lock_is_never_treated_as_ours_or_released() {
    let store = Tl2::init([10, 20]);
    let mut scratch = Tl2::scratch::<1, 2>();
    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    store.cells[1].lock.store(1, SeqCst);
    tx.write(0, 99).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    state(&store, &scratch, 1, [10, 20], [0, 1]);

    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    tx.write(0, 99).unwrap();
    tx.write(1, 98).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    state(&store, &scratch, 1, [10, 20], [0, 1]);
    store.cells[1].lock.store(0, SeqCst);
    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    tx.write(1, 21).unwrap();
    tx.commit().unwrap();
    state(&store, &scratch, 2, [10, 21], [0, 4]);
}

fn update_both_after_rebase(
    store: &Store<2>,
    scratch: &mut Scratch<2, 2, Counts>,
    limit: Version,
    old: [u32; 2],
    new: [u32; 2],
) {
    let mut tx = Tl2WithCounters::begin(store, scratch).unwrap();
    assert_eq!(tx.read(0), Ok(old[0]));
    assert_eq!(tx.read(1), Ok(old[1]));
    tx.write(0, new[0]).unwrap();
    tx.write(1, new[1]).unwrap();
    tx.commit_with_limit(limit).unwrap();
    state(store, scratch, 1, new, [2; 2]);
    let diagnostics = Tl2WithCounters::take_counters(scratch).unwrap();
    assert_eq!(diagnostics.cas_attempts, Some(3));
    assert_eq!(diagnostics.validations, Some(1));
}

#[test]
fn exhaustion_allows_reads_and_never_wraps_or_leaks_a_lock() {
    for limit in [2, MAX_VERSION] {
        let mut store = Tl2::init([10, 20]);
        let mut scratch = Tl2WithCounters::scratch::<2, 2>();
        for cycle in 0..2 {
            // Skip the remaining uninteresting reservations.
            store.clock.store(limit - 1, SeqCst);
            let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
            tx.write(0, 11 + cycle).unwrap();
            tx.commit_with_limit(limit).unwrap();
            let values = [11 + cycle, 20 + cycle];
            let locks = [limit << 1, Version::from(cycle) << 1];
            state(&store, &scratch, limit, values, locks);

            let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
            tx.write(1, 99).unwrap();
            tx.write(0, 99).unwrap();
            let result = if limit == MAX_VERSION {
                tx.commit()
            } else {
                tx.commit_with_limit(limit)
            };
            assert_eq!(result, Err(Fault::VersionExhausted));
            state(&store, &scratch, limit, values, locks);
            // Only the first of these two attempts reached the clock CAS.
            #[cfg(feature = "clock-cas")]
            assert_eq!(
                scratch.counts.specialization().unwrap().clock_cas_attempts,
                1
            );
            assert_eq!(
                Tl2WithCounters::take_counters(&mut scratch),
                counts(4, 1, 1)
            );

            let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
            assert_eq!(tx.read(0), Ok(values[0]));
            tx.commit_with_limit(limit).unwrap();
            state(&store, &scratch, limit, values, locks);
            assert_eq!(
                Tl2WithCounters::take_counters(&mut scratch),
                counts(0, 0, 0)
            );

            Tl2WithCounters::rebase(&mut store).unwrap();
            state(&store, &scratch, 0, values, [0; 2]);
            update_both_after_rebase(
                &store,
                &mut scratch,
                limit,
                values,
                [10 + cycle, 21 + cycle],
            );
        }
    }
}

#[test]
fn failed_validation_can_consume_the_last_reservation() {
    for limit in [2, MAX_VERSION] {
        let mut store = Tl2::init([10, 20]);
        store.clock.store(limit - 2, SeqCst);
        let mut scratch = Tl2WithCounters::scratch::<2, 2>();
        let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(1), Ok(20));
        update(&store, 1, 21).unwrap();
        tx.write(0, 99).unwrap();
        assert_eq!(
            tx.commit_with_limit(limit),
            Err(Fault::Conflict(Validation))
        );
        let locks = [0, (limit - 1) << 1];
        state(&store, &scratch, limit, [10, 21], locks);

        let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
        tx.write(1, 99).unwrap();
        assert_eq!(tx.commit_with_limit(limit), Err(Fault::VersionExhausted));
        state(&store, &scratch, limit, [10, 21], locks);

        let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(1), Ok(21));
        tx.commit_with_limit(limit).unwrap();
        state(&store, &scratch, limit, [10, 21], locks);

        Tl2WithCounters::rebase(&mut store).unwrap();
        state(&store, &scratch, 0, [10, 21], [0; 2]);
        assert_eq!(
            Tl2WithCounters::take_counters(&mut scratch),
            counts(3, 1, 1)
        );
        update_both_after_rebase(&store, &mut scratch, limit, [10, 21], [11, 22]);
    }
}

#[test]
fn prepared_segments_must_still_have_initial_lock_words() {
    let mut cells = [Tl2::init_cell(9), Tl2::init_cell(8)];
    for word in [1, 2, Version::MAX - 1, Version::MAX] {
        cells[1].lock.store(word, SeqCst);
        let locked = word & LOCKED != 0;
        assert_eq!(
            Tl2::check_segment(&cells, true),
            Err(if locked {
                RebaseError::Locked
            } else {
                RebaseError::Mismatch
            })
        );
        assert_eq!(
            Tl2WithCounters::check_segment(&cells, false),
            if locked {
                Err(RebaseError::Locked)
            } else {
                Ok(())
            }
        );
        assert_eq!(cells[1].lock.load(SeqCst), word);
    }
    cells[1].lock.store(20, SeqCst);
    Tl2::reset_segment(&mut cells);
    Tl2::check_segment(&cells, true).unwrap();
    assert_eq!(cells.map(Tl2::into_value), [9, 8]);
}

#[test]
fn rebase_rejects_any_locked_word_before_changing_anything() {
    let mut store = Tl2::init([10, 20]);
    update(&store, 0, 11).unwrap();
    update(&store, 1, 21).unwrap();
    let mut scratch = Tl2::scratch::<2, 2>();
    for locks in [[3, 4], [2, 1], [2, Version::MAX]] {
        for (cell, lock) in store.cells.iter().zip(locks) {
            cell.lock.store(lock, SeqCst);
        }
        assert_eq!(Tl2::rebase(&mut store), Err(RebaseError::Locked));
        state(&store, &scratch, 2, [11, 21], locks);
        assert_eq!(
            Tl2WithCounters::rebase(&mut store),
            Err(RebaseError::Locked)
        );
        state(&store, &scratch, 2, [11, 21], locks);
    }
    // Remove only the injected fault.
    store.cells[1].lock.store(4, SeqCst);
    Tl2::rebase(&mut store).unwrap();
    state(&store, &scratch, 0, [11, 21], [0; 2]);
    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(11));
    assert_eq!(tx.read(1), Ok(21));
    tx.write(0, 12).unwrap();
    tx.write(1, 22).unwrap();
    tx.commit().unwrap();
    state(&store, &scratch, 1, [12, 22], [2; 2]);
}

#[test]
fn rebase_handles_empty_fresh_and_active_history_without_observer_calls() {
    static OBSERVED: AtomicU32 = AtomicU32::new(0);
    struct Trace;
    impl Observer for Trace {
        fn step(_: Step) {
            OBSERVED.fetch_add(1, SeqCst);
        }
    }
    let mut empty = Tl2::init([]);
    empty.clock.store(MAX_VERSION, SeqCst);
    Tl2::rebase(&mut empty).unwrap();
    assert_eq!(empty.clock.load(SeqCst), 0);
    let mut store = Tl2::init([u32::MAX, 20]);
    let scratch = Tl2::scratch::<0, 0>();
    Tl2::rebase(&mut store).unwrap();
    state(&store, &scratch, 0, [u32::MAX, 20], [0; 2]);
    update(&store, 1, 21).unwrap();
    for _ in 0..2 {
        Bounded::<Trace, ()>::rebase(&mut store).unwrap();
        state(&store, &scratch, 0, [u32::MAX, 21], [0; 2]);
    }
    assert_eq!(OBSERVED.load(SeqCst), 0);
}

#[test]
fn a_newer_unlocked_version_cannot_enter_an_older_snapshot() {
    let store = Tl2::init([10, 20]);
    let mut scratch = Tl2::scratch::<1, 1>();
    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    tx.write(0, 99).unwrap();
    update(&store, 1, 21).unwrap();
    assert_eq!(tx.read(1), Err(Fault::Conflict(Read)));
    tx.abort();
    state(&store, &scratch, 1, [10, 21], [0, 2]);

    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(21));
    update(&store, 1, 22).unwrap();
    // A read-only transaction retains its consistent begin snapshot.
    tx.commit().unwrap();
    state(&store, &scratch, 2, [10, 22], [0, 4]);
}

#[test]
fn diagnostics_include_failed_lookups_aborts_and_reuse_until_taken() {
    assert_eq!(
        Tl2WithCounters::ID,
        if Version::BITS == 64 {
            "tl2-bounded-64-diagnostic"
        } else {
            "tl2-bounded-diagnostic"
        }
    );
    assert_ne!(Tl2WithCounters::ID, Tl2::ID);
    let store = Tl2::init([10, 20]);
    let mut scratch = Tl2WithCounters::scratch::<1, 1>();
    let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    assert_eq!(tx.read(0), Ok(10));
    tx.write(0, 99).unwrap();
    assert_eq!(tx.read(1), Err(Fault::ReadFull));
    tx.abort();
    state(&store, &scratch, 0, [10, 20], [0, 0]);

    let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
    tx.write(1, 99).unwrap();
    assert_eq!(tx.write(0, 99), Err(Fault::WriteFull));
    tx.abort();
    state(&store, &scratch, 0, [10, 20], [0, 0]);

    let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    tx.write(0, 11).unwrap();
    tx.write(0, 12).unwrap();
    assert_eq!(tx.read(0), Ok(12));
    tx.commit().unwrap();
    state(&store, &scratch, 1, [12, 20], [2, 0]);
    // Three lookups before ReadFull, one before WriteFull, two on reuse
    // and two visited entries during validation of the self-locked read.
    assert_eq!(
        Tl2WithCounters::take_counters(&mut scratch),
        counts(2, 1, 8)
    );
    assert_eq!(
        Tl2WithCounters::take_counters(&mut scratch),
        counts(0, 0, 0)
    );
}

#[test]
fn pair_scans_include_checked_misses_and_only_inspected_entries() {
    let store = Tl2WithCounters::init([1, 2]);
    let mut scratch = Tl2WithCounters::scratch::<1, 1>();
    let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read_single(0), Ok(1));
    tx.write_after_single(0, 3).unwrap();
    tx.commit().unwrap();
    // One read at write time, then a read and a write at validation.
    assert_eq!(
        Tl2WithCounters::take_counters(&mut scratch),
        counts(2, 1, 3)
    );

    let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read_single(0), Ok(3));
    tx.write_after_single(1, 4).unwrap();
    tx.commit().unwrap();
    // One mismatched hint and one ordinary read-set entry.
    assert_eq!(
        Tl2WithCounters::take_counters(&mut scratch),
        counts(2, 1, 2)
    );

    let mut tx = Tl2WithCounters::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read_single(0), Ok(3));
    tx.write_after_single(0, 5).unwrap();
    update(&store, 0, 6).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    assert_eq!(
        Tl2WithCounters::take_counters(&mut scratch),
        counts(2, 1, 3)
    );
    state(&store, &scratch, 4, [6, 4], [6, 4]);

    let mut full = Tl2WithCounters::scratch::<1, 0>();
    let mut tx = Tl2WithCounters::begin(&store, &mut full).unwrap();
    assert_eq!(tx.read_single(0), Ok(6));
    assert_eq!(tx.write_after_single(0, 7), Err(Fault::WriteFull));
    tx.abort();
    assert_eq!(Tl2WithCounters::take_counters(&mut full), counts(0, 0, 0));
}

#[test]
fn bounds_drop_and_forgotten_guards_cannot_transfer_old_entries() {
    let store = Tl2::init([10, 20]);
    let mut scratch = Tl2::scratch::<1, 1>();
    for slot in [2, usize::MAX] {
        let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(10));
        tx.write(1, 99).unwrap();
        assert_eq!(tx.read(slot), Err(Fault::OutOfBounds));
        tx.abort();
        state(&store, &scratch, 0, [10, 20], [0, 0]);
        let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
        tx.write(0, 99).unwrap();
        assert_eq!(tx.write(slot, 99), Err(Fault::OutOfBounds));
        tx.abort();
        state(&store, &scratch, 0, [10, 20], [0, 0]);
    }
    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    tx.write(1, 99).unwrap();
    tx.prepare(MAX_VERSION).unwrap();
    drop(tx);
    state(&store, &scratch, 1, [10, 20], [0, 0]);
    let mut tx = Tl2::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    tx.write(1, 99).unwrap();
    core::mem::forget(tx);
    let empty = Tl2::init([]);
    Tl2::begin(&empty, &mut scratch).unwrap().commit().unwrap();
    assert_eq!(Tl2::into_values(empty), []);
    state(&store, &scratch, 1, [10, 20], [0, 0]);
}

#[test]
fn segmented_self_lock_distinguishes_high_bits_and_rolls_back_at_exhaustion() {
    use crate::segmented_tests::{Limit, Table, maintain};

    // The first reservation crosses the old 31-bit ceiling on a wide store.
    // Its lock differs from the initial word only in the upper half.
    exercise::<Limit<{ (1 << (Version::BITS / 2 - 1)) + 1 }>>();
    exercise::<Native>();

    fn exercise<H: Observer>() {
        let limit = version::limit::<H>(MAX_VERSION);
        let mut store = Tl2::init([10, 20]);
        store.clock.store(limit - 2, SeqCst);
        let mut segments = [[30, 40].map(Tl2::init_cell)];
        let mut cx = Tl2WithCounters::scratch::<1, 2>();
        let mut rival = Tl2::scratch::<0, 2>();
        let mut tx =
            Bounded::<H, Counts>::begin_with_segments(&store, &mut cx, Table(&segments)).unwrap();
        assert_eq!(tx.read(2), Ok(30));
        tx.write(0, 99).unwrap();
        tx.write(2, 99).unwrap();

        let mut other =
            Bounded::<H, ()>::begin_with_segments(&store, &mut rival, Table(&segments)).unwrap();
        other.write(0, 11).unwrap();
        other.write(2, 30).unwrap();
        other.commit().unwrap();
        let lock = (limit - 1) << 1;
        assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
        state(&store, &cx, limit, [11, 20], [lock, 0]);
        assert_eq!(segments[0][0].lock.load(SeqCst), lock);

        let mut tx =
            Bounded::<H, Counts>::begin_with_segments(&store, &mut cx, Table(&segments)).unwrap();
        tx.write(0, 99).unwrap();
        tx.write(2, 99).unwrap();
        assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        state(&store, &cx, limit, [11, 20], [lock, 0]);
        assert_eq!(segments[0][0].lock.load(SeqCst), lock);
        assert_eq!(segments[0][0].value.load(SeqCst), 30);

        maintain::<Tl2WithCounters, _>(&mut store, &mut segments, &[]).unwrap();
        state(&store, &cx, 0, [11, 20], [0; 2]);
        assert_eq!(segments[0][0].lock.load(SeqCst), 0);
        let mut tx =
            Bounded::<H, Counts>::begin_with_segments(&store, &mut cx, Table(&segments)).unwrap();
        assert_eq!(tx.read(2), Ok(30));
        tx.write(0, 12).unwrap();
        tx.write(2, 31).unwrap();
        tx.commit().unwrap();
        state(&store, &cx, 1, [12, 20], [2, 0]);
        assert_eq!(segments[0][0].lock.load(SeqCst), 2);
        assert_eq!(segments.map(|s| s.map(Tl2::into_value)), [[31, 40]]);
    }
}

#[test]
fn controlled_validation_failure_preserves_reservation_and_restores_lock_before_exit() {
    use crate::controlled::tests::{Boundary::*, Probe, check};
    type B = crate::Controlled<Bounded<Probe, ()>, Probe>;
    let store = B::init([10, 20]);
    let mut scratch = B::scratch::<1, 1>();
    let mut tx = B::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    update(&store, 1, 25).unwrap();
    tx.write(0, 99).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    check(10, &[Enter(4), Exit(10)]);
    state(&store, &scratch, 2, [10, 25], [0, 2]);
    let mut tx = B::begin(&store, &mut scratch).unwrap();
    tx.write(0, 15).unwrap();
    tx.commit().unwrap();
    check(7, &[Enter(1), Exit(7)]);
    state(&store, &scratch, 3, [15, 25], [6, 2]);
}
