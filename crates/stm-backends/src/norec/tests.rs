use super::*;
use crate::atomic::Step;
use core::sync::atomic::AtomicU32;
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::ConflictReason::*;

const fn fixture() -> Store<3> {
    Store {
        seq: AtomicVersion::new(0),
        cells: [Cell::new(10), Cell::new(20), Cell::new(30)],
    }
}

fn state<const R: usize, const W: usize, D>(
    store: &Store<3>,
    scratch: &Scratch<R, W, D>,
    seq: Version,
    values: [u32; 3],
) {
    assert_eq!(store.seq.load(SeqCst), seq);
    assert_eq!(
        store.cells.each_ref().map(|c| norec_value(c).load(SeqCst)),
        values
    );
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

fn update(store: &Store<3>, slot: usize, value: u32) -> Result<(), Fault> {
    let mut scratch = Norec::scratch::<0, 1>();
    let mut tx = Norec::begin(store, &mut scratch)?;
    tx.write(slot, value)?;
    tx.commit()
}

#[test]
fn revalidation_discards_the_candidate_even_on_an_unrelated_update() {
    use super::version::{Cas, Load, Store};
    use Step::{Candidate, Store as StoreValue};
    static DB: super::Store<3> = fixture();
    static INDEX: AtomicU32 = AtomicU32::new(0);
    static ERRORS: AtomicU32 = AtomicU32::new(0);
    const EXPECTED: &[Step] = &[
        Load(0),
        Candidate(0, 10),
        Load(0),
        Candidate(1, 20),
        Load(2),
        Load(2),
        Candidate(0, 10),
        Load(2),
        Candidate(1, 20),
        Load(2),
        // A second update changes the next target before its sequence check.
        Candidate(2, 31),
        Load(4),
        Load(4),
        Candidate(0, 10),
        Candidate(1, 20),
        Load(4),
        Candidate(2, 32),
        Load(4),
        Cas(Ok(4)),
        StoreValue(11),
        StoreValue(21),
        Store(6),
    ];
    struct Rival;
    impl Observer for Rival {
        fn step(step: Step) {
            let i = INDEX.fetch_add(1, SeqCst);
            if EXPECTED.get(i as usize) != Some(&step) {
                ERRORS.fetch_add(1, SeqCst);
            }
            // Verify the effects of both commits outside the observer.
            if i == 3 {
                let _ = update(&DB, 2, 31);
            } else if i == 10 {
                let _ = update(&DB, 2, 32);
            }
        }
    }

    assert_eq!(
        Norec::ID,
        if Version::BITS == 64 {
            "norec-bounded-64"
        } else {
            "norec-bounded"
        }
    );
    assert_eq!(Bounded::<Rival, ()>::ID, Norec::ID);
    let mut scratch = NorecWithCounters::scratch::<3, 2>();
    let mut tx = Bounded::<Rival, Counts>::begin(&DB, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    assert_eq!(tx.read(1), Ok(20));
    assert_eq!(tx.read(2), Ok(32));
    tx.write(0, 99).unwrap();
    tx.write(1, 21).unwrap();
    tx.write(0, 11).unwrap();
    assert_eq!(tx.read(0), Ok(11));
    tx.commit().unwrap();
    assert_eq!(INDEX.load(SeqCst) as usize, EXPECTED.len());
    assert_eq!(ERRORS.load(SeqCst), 0);
    state(&DB, &scratch, 6, [11, 21, 32]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(1, 2, 9)
    );
}

#[test]
fn changed_read_or_second_change_never_returns_a_candidate() {
    static DB: Store<3> = fixture();
    static INDEX: AtomicU32 = AtomicU32::new(0);
    struct Rival<const AT: u32, const SLOT: usize, const VALUE: u32>;
    impl<const AT: u32, const SLOT: usize, const VALUE: u32> Observer for Rival<AT, SLOT, VALUE> {
        fn step(_: Step) {
            if INDEX.fetch_add(1, SeqCst) == AT {
                let _ = update(&DB, SLOT, VALUE);
            }
        }
    }

    let mut scratch = NorecWithCounters::scratch::<2, 1>();
    let mut tx = Bounded::<Rival<3, 0, 11>, Counts>::begin(&DB, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    tx.write(2, 99).unwrap();
    // The other writer changes an earlier read after this candidate.
    assert_eq!(tx.read(1), Err(Fault::Conflict(Validation)));
    tx.abort();
    state(&DB, &scratch, 2, [11, 20, 30]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(0, 1, 3)
    );

    INDEX.store(0, SeqCst);
    let mut tx = Bounded::<Rival<6, 0, 12>, Counts>::begin(&DB, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(11));
    tx.write(2, 99).unwrap();
    update(&DB, 1, 21).unwrap();
    // The read set matched, then the sequence changed before the final load.
    assert_eq!(tx.read(1), Err(Fault::Conflict(Validation)));
    tx.abort();
    state(&DB, &scratch, 6, [12, 21, 30]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(0, 1, 3)
    );

    INDEX.store(0, SeqCst);
    let mut tx = Bounded::<Rival<8, 1, 23>, Counts>::begin(&DB, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(12));
    tx.write(2, 99).unwrap();
    update(&DB, 1, 22).unwrap();
    // A new update after the reread cannot trigger another validation.
    assert_eq!(tx.read(1), Err(Fault::Conflict(Read)));
    tx.abort();
    state(&DB, &scratch, 10, [12, 23, 30]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(0, 1, 3)
    );

    let mut tx = NorecWithCounters::begin(&DB, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(12));
    assert_eq!(tx.read(1), Ok(23));
    tx.write(2, 31).unwrap();
    tx.commit().unwrap();
    state(&DB, &scratch, 12, [12, 23, 31]);
}

#[test]
fn repeated_reads_and_buffered_writes_retain_the_original_observation() {
    let db = fixture();
    let mut scratch = NorecWithCounters::scratch::<1, 1>();
    let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    update(&db, 1, 21).unwrap();
    assert_eq!(tx.read(1), Err(Fault::Conflict(Validation)));
    tx.abort();
    state(&db, &scratch, 2, [10, 21, 30]);

    let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(21));
    tx.write(1, 99).unwrap();
    update(&db, 1, 22).unwrap();
    assert_eq!(tx.read(1), Ok(99));
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    state(&db, &scratch, 4, [10, 22, 30]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(1, 2, 4)
    );

    let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(22));
    tx.write(1, 23).unwrap();
    // NOrec accepts an intervening change that has been undone.
    update(&db, 1, 24).unwrap();
    update(&db, 1, 22).unwrap();
    tx.commit().unwrap();
    state(&db, &scratch, 10, [10, 23, 30]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(2, 1, 1)
    );
}

#[test]
fn two_lost_cas_attempts_do_not_start_a_third() {
    static DB: Store<3> = fixture();
    static INDEX: AtomicU32 = AtomicU32::new(0);
    struct Rival;
    impl Observer for Rival {
        fn step(_: Step) {
            // Begin, candidate, check, failed CAS, validation start,
            // earlier value, validation end. Intervene before CAS #2.
            if INDEX.fetch_add(1, SeqCst) == 6 {
                let _ = update(&DB, 2, 32);
            }
        }
    }

    let mut scratch = NorecWithCounters::scratch::<1, 2>();
    let mut tx = Bounded::<Rival, Counts>::begin(&DB, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    tx.write(0, 99).unwrap();
    tx.write(1, 99).unwrap();
    update(&DB, 2, 31).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(INDEX.load(SeqCst), 8);
    state(&DB, &scratch, 4, [10, 20, 32]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(2, 1, 2)
    );

    let mut tx = NorecWithCounters::begin(&DB, &mut scratch).unwrap();
    tx.write(0, 11).unwrap();
    tx.write(1, 21).unwrap();
    tx.commit().unwrap();
    state(&DB, &scratch, 6, [11, 21, 32]);
}

#[test]
fn odd_sequence_prevents_progress_without_being_released_by_a_contender() {
    let db = fixture();
    let mut reader = NorecWithCounters::scratch::<1, 1>();
    let mut writer = NorecWithCounters::scratch::<1, 1>();
    let mut a = NorecWithCounters::begin(&db, &mut reader).unwrap();
    let mut b = NorecWithCounters::begin(&db, &mut writer).unwrap();
    a.write(0, 99).unwrap();
    b.write(1, 99).unwrap();
    db.seq.store(1, SeqCst);
    assert_eq!(a.read(1), Err(Fault::Conflict(Validation)));
    a.abort();
    state(&db, &reader, 1, [10, 20, 30]);
    assert_eq!(b.commit(), Err(Fault::Conflict(Validation)));
    state(&db, &writer, 1, [10, 20, 30]);
    assert!(matches!(
        NorecWithCounters::begin(&db, &mut writer),
        Err(Fault::Conflict(Begin))
    ));
    state(&db, &writer, 1, [10, 20, 30]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut reader),
        counts(0, 1, 1)
    );
    assert_eq!(
        NorecWithCounters::take_counters(&mut writer),
        counts(1, 1, 0)
    );
    db.seq.store(2, SeqCst);
    for scratch in [&mut reader, &mut writer] {
        let mut tx = NorecWithCounters::begin(&db, scratch).unwrap();
        assert_eq!(tx.read(1), Ok(20));
        tx.write(0, 11).unwrap();
        tx.commit().unwrap();
    }
    state(&db, &writer, 6, [11, 20, 30]);
}

#[test]
fn exhaustion_is_checked_again_before_a_second_cas_and_readers_still_finish() {
    assert_eq!(MAX_SEQUENCE, Version::MAX - 1);
    for limit in [2, MAX_SEQUENCE] {
        let mut db = fixture();
        db.seq.store(limit - 2, SeqCst);
        let mut scratch = NorecWithCounters::scratch::<1, 2>();
        let mut rival = Norec::scratch::<0, 1>();
        let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(10));
        tx.write(0, 99).unwrap();
        tx.write(1, 99).unwrap();
        let mut last = Norec::begin(&db, &mut rival).unwrap();
        last.write(2, 31).unwrap();
        last.commit_with_limit(limit).unwrap();
        state(&db, &rival, limit, [10, 20, 31]);
        assert_eq!(tx.commit_with_limit(limit), Err(Fault::VersionExhausted));
        state(&db, &scratch, limit, [10, 20, 31]);
        let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
        tx.write(1, 99).unwrap();
        let result = if limit == MAX_SEQUENCE {
            tx.commit()
        } else {
            tx.commit_with_limit(limit)
        };
        assert_eq!(result, Err(Fault::VersionExhausted));
        state(&db, &scratch, limit, [10, 20, 31]);
        let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(2), Ok(31));
        tx.commit_with_limit(limit).unwrap();
        state(&db, &scratch, limit, [10, 20, 31]);
        NorecWithCounters::rebase(&mut db).unwrap();
        state(&db, &scratch, 0, [10, 20, 31]);
        // Exactly one failed CAS and a successful validation. The new
        // snapshot hit the limit before CAS #2. Rebase preserves counts.
        assert_eq!(
            NorecWithCounters::take_counters(&mut scratch),
            counts(1, 1, 2)
        );
        assert_eq!(
            NorecWithCounters::take_counters(&mut scratch),
            counts(0, 0, 0)
        );
        let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(2), Ok(31));
        tx.write(0, 11).unwrap();
        tx.write(1, 21).unwrap();
        tx.commit_with_limit(limit).unwrap();
        state(&db, &scratch, 2, [11, 21, 31]);
    }
}

#[test]
fn rebase_rejects_odd_and_handles_empty_and_repeated_cycles() {
    struct Trace;
    impl Observer for Trace {
        fn step(_: Step) {
            panic!("maintenance must not invoke attempt instrumentation")
        }
    }
    let mut empty = Norec::init([]);
    Bounded::<Trace, ()>::rebase(&mut empty).unwrap();
    let mut db = fixture();
    let mut scratch = Norec::scratch::<3, 3>();
    for odd in [1, 3, Version::MAX] {
        db.seq.store(odd, SeqCst);
        assert_eq!(Norec::rebase(&mut db), Err(RebaseError::Locked));
        assert_eq!(NorecWithCounters::rebase(&mut db), Err(RebaseError::Locked));
        state(&db, &scratch, odd, [10, 20, 30]);
    }
    db.seq.store(0, SeqCst);
    for cycle in 0..3 {
        let old = [10 + cycle, 20 + cycle, 30 + cycle];
        for _ in 0..2 {
            Bounded::<Trace, Counts>::rebase(&mut db).unwrap();
            state(&db, &scratch, 0, old);
        }
        let mut tx = Norec::begin(&db, &mut scratch).unwrap();
        for (i, v) in old.into_iter().enumerate() {
            assert_eq!(tx.read(i), Ok(v));
            tx.write(i, v + 1).unwrap();
        }
        tx.commit_with_limit(2).unwrap();
        let new = old.map(|v| v + 1);
        state(&db, &scratch, 2, new);
        let mut tx = Norec::begin(&db, &mut scratch).unwrap();
        tx.write(2, 0).unwrap();
        assert_eq!(tx.commit_with_limit(2), Err(Fault::VersionExhausted));
        state(&db, &scratch, 2, new);
    }
}

#[test]
fn read_only_finishes_at_the_last_validated_snapshot() {
    let db = fixture();
    let mut scratch = NorecWithCounters::scratch::<1, 0>();
    let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    update(&db, 1, 21).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    update(&db, 0, 11).unwrap();
    tx.commit().unwrap();
    state(&db, &scratch, 4, [11, 21, 30]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(0, 1, 2)
    );
}

#[test]
fn diagnostics_include_failed_lookups_and_aborts_until_taken() {
    assert_eq!(
        NorecWithCounters::ID,
        if Version::BITS == 64 {
            "norec-bounded-64-diagnostic"
        } else {
            "norec-bounded-diagnostic"
        }
    );
    let db = fixture();
    let mut scratch = NorecWithCounters::scratch::<1, 1>();
    let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    tx.write(0, 99).unwrap();
    assert_eq!(tx.read(1), Err(Fault::ReadFull));
    tx.abort();
    state(&db, &scratch, 0, [10, 20, 30]);
    let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
    tx.write(1, 99).unwrap();
    assert_eq!(tx.write(2, 99), Err(Fault::WriteFull));
    tx.abort();
    state(&db, &scratch, 0, [10, 20, 30]);
    let mut tx = NorecWithCounters::begin(&db, &mut scratch).unwrap();
    tx.write(1, 21).unwrap();
    tx.commit().unwrap();
    state(&db, &scratch, 2, [10, 21, 30]);
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(1, 0, 3)
    );
    assert_eq!(
        NorecWithCounters::take_counters(&mut scratch),
        counts(0, 0, 0)
    );
}

#[test]
fn bounds_drop_and_forgotten_guards_cannot_transfer_entries_to_another_store() {
    let db = fixture();
    let mut scratch = Norec::scratch::<1, 1>();
    for slot in [3, usize::MAX] {
        let mut tx = Norec::begin(&db, &mut scratch).unwrap();
        tx.write(1, 99).unwrap();
        assert_eq!(tx.read(slot), Err(Fault::OutOfBounds));
        tx.abort();
        state(&db, &scratch, 0, [10, 20, 30]);
        let mut tx = Norec::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(10));
        tx.write(0, 99).unwrap();
        assert_eq!(tx.write(slot, 1), Err(Fault::OutOfBounds));
        drop(tx);
        state(&db, &scratch, 0, [10, 20, 30]);
    }
    let mut tx = Norec::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(2), Ok(30));
    tx.write(1, 99).unwrap();
    core::mem::forget(tx);
    let empty = Norec::init([]);
    Norec::begin(&empty, &mut scratch)
        .unwrap()
        .commit()
        .unwrap();
    assert_eq!(Norec::into_values(empty), []);
    state(&db, &scratch, 0, [10, 20, 30]);
    assert_eq!(Norec::take_counters(&mut scratch), None);
}

#[test]
fn private_values_have_no_per_cell_lock() {
    let store = Norec::init([0; 32]);
    let base = core::ptr::from_ref(&store).addr();
    for (slot, cell) in store.cells.iter().enumerate() {
        let value = core::ptr::from_ref(norec_value(cell)).addr() - base;
        assert_eq!(Norec::cell_offsets::<32>(slot), Some((value, None)));
    }
    assert_eq!(Norec::cell_offsets::<32>(32), None);
    assert_eq!(Norec::cell_offsets::<32>(usize::MAX), None);
}

#[test]
fn segmented_revalidation_distinguishes_high_bits_and_checks_the_last_sequence() {
    use crate::segmented_tests::{Limit, Table, maintain};

    // In a wide store the first case crosses the old 32-bit ceiling.
    exercise::<Limit<{ 1 << (Version::BITS / 2) }>>();
    exercise::<Native>();

    fn exercise<H: Observer>() {
        let limit = version::limit::<H>(MAX_SEQUENCE);
        let mut store = fixture();
        const STRIDE: Version = 1 << (Version::BITS / 2);
        store.seq.store(limit - STRIDE, SeqCst);
        let mut segments = [[40, 50].map(Norec::init_cell)];
        let mut cx = NorecWithCounters::scratch::<1, 2>();
        let mut rival = Norec::scratch::<0, 2>();
        let mut tx =
            Bounded::<H, Counts>::begin_with_segments(&store, &mut cx, Table(&segments)).unwrap();
        assert_eq!(tx.read(3), Ok(40));
        tx.write(0, 99).unwrap();
        tx.write(3, 99).unwrap();
        // Skip intervening unrelated writes. After the rival's commit,
        // the sequence differs from our snapshot only in its upper half.
        store.seq.store(limit - 2, SeqCst);
        let mut other =
            Bounded::<H, ()>::begin_with_segments(&store, &mut rival, Table(&segments)).unwrap();
        other.write(0, 11).unwrap();
        other.write(3, 41).unwrap();
        other.commit().unwrap();
        assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
        state(&store, &cx, limit, [11, 20, 30]);
        assert_eq!(NorecWithCounters::take_counters(&mut cx), counts(1, 1, 2));

        let mut tx =
            Bounded::<H, Counts>::begin_with_segments(&store, &mut cx, Table(&segments)).unwrap();
        tx.write(0, 99).unwrap();
        tx.write(3, 99).unwrap();
        assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        state(&store, &cx, limit, [11, 20, 30]);
        assert_eq!(NorecWithCounters::take_counters(&mut cx), counts(0, 0, 1));
        assert_eq!(norec_value(&segments[0][0]).load(SeqCst), 41);
        maintain::<NorecWithCounters, _>(&mut store, &mut segments, &[]).unwrap();
        state(&store, &cx, 0, [11, 20, 30]);
        let mut tx =
            Bounded::<H, Counts>::begin_with_segments(&store, &mut cx, Table(&segments)).unwrap();
        assert_eq!(tx.read(3), Ok(41));
        tx.write(0, 12).unwrap();
        tx.write(3, 42).unwrap();
        tx.commit().unwrap();
        state(&store, &cx, 2, [12, 20, 30]);
        assert_eq!(segments.map(|s| s.map(Norec::into_value)), [[42, 50]]);
    }
}

#[test]
fn controlled_cas_releases_before_validation_and_reenters_only_after_limit_check() {
    use crate::controlled::tests::{Boundary::*, Probe, check};
    static DB: Store<3> = fixture();
    static STEP: AtomicU32 = AtomicU32::new(0);
    struct Rival;
    impl Observer for Rival {
        fn step(event: Step) {
            Probe::step(event);
            // Lose the second CAS after a successful empty-set validation.
            if STEP.fetch_add(1, SeqCst) == 3 {
                let _ = update(&DB, 2, 32);
            }
        }
    }
    type B = crate::Controlled<Bounded<Rival, ()>, Probe>;
    let mut scratch = B::scratch::<0, 1>();
    let mut tx = B::begin(&DB, &mut scratch).unwrap();
    tx.write(0, 99).unwrap();
    update(&DB, 2, 31).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    check(5, &[Enter(1), Exit(2), Enter(4), Exit(5)]);
    state(&DB, &scratch, 4, [10, 20, 32]);

    let mut tx = B::begin(&DB, &mut scratch).unwrap();
    tx.write(0, 99).unwrap();
    update(&DB, 2, 33).unwrap();
    assert_eq!(tx.commit_with_limit(6), Err(Fault::VersionExhausted));
    check(4, &[Enter(1), Exit(2)]);
    state(&DB, &scratch, 6, [10, 20, 33]);

    let mut tx = B::begin(&DB, &mut scratch).unwrap();
    tx.write(0, 11).unwrap();
    tx.commit().unwrap();
    check(4, &[Enter(1), Exit(4)]);
    state(&DB, &scratch, 8, [11, 20, 33]);
}
