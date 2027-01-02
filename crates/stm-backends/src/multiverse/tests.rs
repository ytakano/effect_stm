use super::*;
use crate::atomic::Step;
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::{
    BranchWrites,
    ConflictReason::{Begin, Read, Validation, WriteLock},
};

fn registered<const R: usize, const W: usize>() -> Scratch<R, W, ()> {
    let mut cx = Multiverse::scratch();
    cx.versioned_next = true;
    cx
}

fn history(cell: &Cell) -> [(Version, Version, u32); HISTORY] {
    cell.history.each_ref().map(|old| {
        (
            old.from.load(SeqCst),
            old.until.load(SeqCst),
            old.value.load(SeqCst),
        )
    })
}

fn state<const N: usize>(
    store: &Store<N>,
    seq: Version,
    cells: [(Version, u32); N],
    stamps: &[Version],
) {
    assert_eq!(store.seq.load(SeqCst), seq);
    assert_eq!(
        store
            .cells
            .each_ref()
            .map(|cell| (cell.from.load(SeqCst), cell.value.load(SeqCst))),
        cells
    );
    let mut registered = [0; READERS];
    registered[..stamps.len()].copy_from_slice(stamps);
    assert_eq!(
        store.readers.each_ref().map(|word| word.load(SeqCst)),
        registered
    );
}

fn update<const N: usize>(store: &Store<N>, slot: usize, val: u32) {
    let mut cx = Multiverse::scratch::<0, 1>();
    let mut tx = Multiverse::begin(store, &mut cx).unwrap();
    tx.write(slot, val).unwrap();
    tx.commit().unwrap();
}

fn counts(cas: u64, checks: u64, entries: u64) -> Option<Counters> {
    Some(Counters {
        cas_attempts: Some(cas),
        validations: Some(checks),
        scanned_entries: Some(entries),
    })
}

#[test]
fn offsets_span_the_entire_cell() {
    let store = Multiverse::init([0; 33]);
    let base = core::ptr::from_ref(&store).addr();
    for (i, cell) in store.cells.iter().enumerate() {
        let first = core::ptr::from_ref(&cell.value).addr() - base;
        let last = core::ptr::from_ref(&cell.history[HISTORY - 1].value).addr() - base;
        assert_eq!(Multiverse::cell_offsets::<33>(i), Some((first, Some(last))));
    }
    assert_eq!(Multiverse::cell_offsets::<33>(usize::MAX), None);
}

#[test]
fn conflict_switches_modes_and_a_stale_reader_cannot_promote() {
    let store = Multiverse::init([10, 20]);
    let mut cx = Multiverse::scratch::<2, 1>();
    let mut tx = Multiverse::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    update(&store, 1, 21);
    assert_eq!(tx.read(1), Err(Fault::Conflict(Read)));
    tx.abort();
    state(&store, 4, [(2, 10), (4, 21)], &[]);
    assert_eq!(history(&store.cells[1]), [(0, 0, 0); HISTORY]);

    let mut tx = Multiverse::begin(&store, &mut cx).unwrap();
    state(&store, 4, [(2, 10), (4, 21)], &[4]);
    assert_eq!(tx.read(0), Ok(10));
    update(&store, 0, 11);
    update(&store, 1, 22);
    assert_eq!(tx.read(0), Ok(10));
    assert_eq!(tx.read(1), Ok(21));
    assert_eq!(tx.write(1, 99), Err(Fault::Conflict(Validation)));
    state(&store, 8, [(6, 11), (8, 22)], &[]);
    tx.abort();

    let mut tx = Multiverse::begin(&store, &mut cx).unwrap();
    assert!(tx.registration.is_some());
    assert_eq!(tx.read(0), Ok(11));
    tx.write(0, 12).unwrap();
    assert!(tx.registration.is_none());
    assert_eq!(tx.read(0), Ok(12));
    update(&store, 0, 13);
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    state(&store, 10, [(10, 13), (8, 22)], &[]);
    let mut tx = Multiverse::begin(&store, &mut cx).unwrap();
    assert!(tx.registration.is_some());
    assert_eq!(tx.read(0), Ok(13));
    tx.write(0, 14).unwrap();
    tx.commit().unwrap();
    let tx = Multiverse::begin(&store, &mut cx).unwrap();
    assert!(tx.registration.is_none());
    tx.commit().unwrap();
    state(&store, 12, [(12, 14), (8, 22)], &[]);
    assert_eq!(Multiverse::take_counters(&mut cx), None);
}

#[test]
fn shared_read_after_promotion_rejects_a_concurrent_pair_update() {
    for (keep_history, restore) in [(false, false), (true, false), (false, true), (true, true)] {
        let store = Multiverse::init([60, 40]);
        let mut cx = registered::<2, 1>();
        let mut tx = Multiverse::begin(&store, &mut cx).unwrap();
        if restore {
            assert_eq!(tx.save_writes(&mut []), Some(0));
        }
        assert_eq!(tx.read(0), Ok(60));
        state(&store, 2, [(2, 60), (2, 40)], &[2]);
        tx.write(0, 99).unwrap();
        if restore {
            assert!(tx.restore_writes(&[]));
            assert!(tx.registration.is_none());
            assert_eq!(tx.read(0), Ok(60));
        }
        state(&store, 2, [(2, 60), (2, 40)], &[]);

        // The promoted attempt must reject the read even if another
        // reader reuses the slot and keeps the old pair available.
        let mut peer = registered::<2, 0>();
        let pinned = keep_history.then(|| Multiverse::begin(&store, &mut peer).unwrap());
        let mut writer = Multiverse::scratch::<0, 2>();
        let mut update = Multiverse::begin(&store, &mut writer).unwrap();
        update.write(0, 30).unwrap();
        update.write(1, 70).unwrap();
        update.commit().unwrap();
        assert_eq!(tx.read(1), Err(Fault::Conflict(Read)));
        tx.abort();

        if let Some(mut reader) = pinned {
            state(&store, 4, [(4, 30), (4, 70)], &[2]);
            assert_eq!(reader.read(0), Ok(60));
            assert_eq!(reader.read(1), Ok(40));
            reader.commit().unwrap();
        }
        state(&store, 4, [(4, 30), (4, 70)], &[]);
        let mut retry = Multiverse::begin(&store, &mut cx).unwrap();
        state(&store, 4, [(4, 30), (4, 70)], &[4]);
        assert_eq!(retry.read(0), Ok(30));
        assert_eq!(retry.read(1), Ok(70));
        retry.commit().unwrap();
        state(&store, 4, [(4, 30), (4, 70)], &[]);
    }
}

#[test]
fn history_full_on_second_cell_restores_sequence_and_never_changes_first_cell() {
    let store = Multiverse::init([10, 20]);
    let mut a = registered::<2, 0>();
    let mut b = registered::<2, 0>();
    let mut c = registered::<2, 0>();
    let mut d = registered::<2, 0>();
    let mut w = Multiverse::scratch::<0, 2>();
    let mut first = Multiverse::begin(&store, &mut a).unwrap();
    let mut same = Multiverse::begin(&store, &mut b).unwrap();
    update(&store, 1, 21);
    let mut second = Multiverse::begin(&store, &mut c).unwrap();
    update(&store, 1, 22);
    let mut current = Multiverse::begin(&store, &mut d).unwrap();
    assert_eq!(first.read(1), Ok(20));
    assert_eq!(second.read(1), Ok(21));
    assert_eq!(current.read(1), Ok(22));

    let mut pair = || {
        let mut tx = Multiverse::begin(&store, &mut w).unwrap();
        tx.write(1, 23).unwrap();
        tx.write(0, 11).unwrap();
        tx.commit()
    };
    let unchanged = |stamps: &[Version]| {
        state(&store, 6, [(2, 10), (6, 22)], stamps);
        assert_eq!(history(&store.cells[0]), [(0, 0, 0); HISTORY]);
        assert_eq!(history(&store.cells[1]), [(2, 4, 20), (4, 6, 21)]);
    };
    unchanged(&[2, 2, 4, 6]);
    assert_eq!(pair(), Err(Fault::Conflict(WriteLock)));
    unchanged(&[2, 2, 4, 6]);
    first.commit().unwrap();
    assert_eq!(pair(), Err(Fault::Conflict(WriteLock)));
    unchanged(&[0, 2, 4, 6]);
    assert_eq!(same.read(1), Ok(20));
    same.abort();
    pair().unwrap();
    state(&store, 8, [(8, 11), (8, 23)], &[0, 0, 4, 6]);
    assert_eq!(history(&store.cells[0]), [(2, 8, 10), (0, 0, 0)]);
    assert_eq!(history(&store.cells[1]), [(6, 8, 22), (4, 6, 21)]);

    // Both historical slots are still protected. Nobody needs the
    // current value, so further updates need no additional space.
    update(&store, 1, 24);
    assert_eq!(second.read(0), Ok(10));
    assert_eq!(second.read(1), Ok(21));
    assert_eq!(current.read(0), Ok(10));
    assert_eq!(current.read(1), Ok(22));
    second.commit().unwrap();
    let mut e = registered::<1, 0>();
    let mut next = Multiverse::begin(&store, &mut e).unwrap();
    update(&store, 1, 25);
    assert_eq!(next.read(1), Ok(24));
    assert_eq!(current.read(1), Ok(22));
    drop(next);
    current.commit().unwrap();
    state(&store, 12, [(8, 11), (12, 25)], &[]);
}

#[test]
fn full_registration_table_allows_drop_and_immediate_slot_reuse() {
    let store = Multiverse::init([1]);
    let mut workers = [(); READERS].map(|_| registered::<1, 0>());
    let mut readers = workers
        .each_mut()
        .map(|cx| Some(Multiverse::begin(&store, cx).unwrap()));
    let mut cx = MultiverseWithCounters::scratch::<1, 0>();
    cx.versioned_next = true;
    assert!(matches!(
        MultiverseWithCounters::begin(&store, &mut cx),
        Err(Fault::Conflict(Begin))
    ));
    assert_eq!(
        MultiverseWithCounters::take_counters(&mut cx),
        counts(8, 0, 8)
    );
    state(&store, 2, [(2, 1)], &[2; READERS]);
    drop(readers[READERS - 1].take());
    let mut tx = MultiverseWithCounters::begin(&store, &mut cx).unwrap();
    state(&store, 2, [(2, 1)], &[2; READERS]);
    update(&store, 0, 2);
    assert_eq!(tx.read(0), Ok(1));
    tx.abort();
    assert_eq!(
        MultiverseWithCounters::take_counters(&mut cx),
        counts(8, 2, 9)
    );
    assert_eq!(
        MultiverseWithCounters::take_counters(&mut cx),
        counts(0, 0, 0)
    );
    state(&store, 4, [(4, 2)], &[2; READERS - 1]);
    drop(readers);
    let mut tx = MultiverseWithCounters::begin(&store, &mut cx).unwrap();
    assert!(tx.registration.is_none());
    assert_eq!(tx.read(0), Ok(2));
    tx.commit().unwrap();
    state(&store, 4, [(4, 2)], &[]);
}

#[test]
fn registration_and_candidate_races_release_exactly_once_and_recheck_sequence() {
    static STORE: Store<1> = Store {
        seq: AtomicVersion::new(2),
        readers: [const { AtomicVersion::new(0) }; READERS],
        cells: [Cell {
            value: AtomicU32::new(10),
            from: AtomicVersion::new(2),
            history: [const {
                HistoryEntry {
                    from: AtomicVersion::new(0),
                    until: AtomicVersion::new(0),
                    value: AtomicU32::new(0),
                }
            }; HISTORY],
        }],
    };
    static RELEASES: AtomicU32 = AtomicU32::new(0);
    struct Race;
    impl Observer for Race {
        fn step(step: Step) {
            let next = match step {
                // The writer samples an empty slot before our first CAS.
                version::Load(2) => 11,
                // On retry the writer sees our unconfirmed registration.
                version::Cas(Ok(0)) if RELEASES.load(SeqCst) == 1 => 12,
                // Interrupt a current lookup and a historical lookup.
                Step::Candidate(0, 12) => 13,
                Step::Candidate(0, 13) => 15,
                version::Store(0) => {
                    RELEASES.fetch_add(1, SeqCst);
                    return;
                }
                _ => return,
            };
            let mut writer = Multiverse::scratch::<0, 1>();
            if let Ok(mut tx) = Multiverse::begin(&STORE, &mut writer)
                && tx.write(0, next).is_ok()
            {
                let _ = tx.commit();
            }
        }
    }
    type Test = Bounded<Race, Counts>;
    let mut cx = Test::scratch::<1, 0>();
    cx.versioned_next = true;
    for (releases, seq, val, old) in [(1, 4, 11, (0, 0, 0)), (2, 6, 12, (4, 6, 11))] {
        assert!(matches!(
            Test::begin(&STORE, &mut cx),
            Err(Fault::Conflict(Begin))
        ));
        state(&STORE, seq, [(seq, val)], &[]);
        assert_eq!(history(&STORE.cells[0]), [old, (0, 0, 0)]);
        assert_eq!(RELEASES.load(SeqCst), releases);
        assert_eq!(Test::take_counters(&mut cx), counts(1, 1, 1));
    }
    let mut tx = Test::begin(&STORE, &mut cx).unwrap();
    assert_eq!(tx.read(0), Err(Fault::Conflict(Read)));
    tx.abort();
    state(&STORE, 8, [(8, 13)], &[]);
    assert_eq!(RELEASES.load(SeqCst), 3);
    assert_eq!(Test::take_counters(&mut cx), counts(1, 2, 1));

    let mut tx = Test::begin(&STORE, &mut cx).unwrap();
    update(&STORE, 0, 14);
    assert_eq!(tx.read(0), Err(Fault::Conflict(Read)));
    drop(tx);
    state(&STORE, 12, [(12, 15)], &[]);
    assert_eq!(RELEASES.load(SeqCst), 4);
    assert_eq!(Test::take_counters(&mut cx), counts(1, 2, 2));

    let mut tx = Test::begin(&STORE, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(15));
    tx.commit().unwrap();
    state(&STORE, 12, [(12, 15)], &[]);
    assert_eq!(RELEASES.load(SeqCst), 5);
}

#[test]
fn exhaustion_preserves_the_last_snapshot_and_pinned_interval() {
    let store = Multiverse::init([10]);
    let last = Version::MAX - 1;
    store.seq.store(last - 2, SeqCst);
    let mut reader = registered::<1, 0>();
    let mut tx = Multiverse::begin(&store, &mut reader).unwrap();
    update(&store, 0, 11);
    let mut cx = MultiverseWithCounters::scratch::<1, 1>();
    cx.versioned_next = true;
    let mut update = MultiverseWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(update.read(0), Ok(11));
    update.write(0, 12).unwrap();
    assert_eq!(update.commit(), Err(Fault::VersionExhausted));
    // Only the registration attempted CAS.
    assert_eq!(
        MultiverseWithCounters::take_counters(&mut cx),
        counts(2, 3, 2)
    );
    state(&store, last, [(last, 11)], &[last - 2]);
    assert_eq!(history(&store.cells[0]), [(2, last, 10), (0, 0, 0)]);
    assert_eq!(tx.read(0), Ok(10));
    tx.commit().unwrap();
    for versioned in [false, true] {
        assert!(!cx.versioned_next);
        cx.versioned_next = versioned;
        let mut tx = MultiverseWithCounters::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read(0), Ok(11));
        tx.commit().unwrap();
        state(&store, last, [(last, 11)], &[]);
    }
}

#[test]
fn bounds_and_capacity_errors_release_registration_on_abort_or_drop() {
    let store = Multiverse::init([10, 20]);
    let mut cx = registered::<1, 0>();
    for (i, fault) in [
        Fault::WriteFull,
        Fault::ReadFull,
        Fault::OutOfBounds,
        Fault::OutOfBounds,
    ]
    .into_iter()
    .enumerate()
    {
        cx.versioned_next = true;
        let mut tx = Multiverse::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read(0), Ok(10));
        let result = match i {
            0 => tx.write(1, 99),
            1 => tx.read(1).map(drop),
            2 => tx.write(2, 99),
            _ => tx.read(usize::MAX).map(drop),
        };
        assert_eq!(result, Err(fault));
        if i == 0 {
            drop(tx);
        } else {
            tx.abort();
        }
        assert!(!cx.versioned_next);
        state(&store, 2, [(2, 10), (2, 20)], &[]);
        let mut tx = Multiverse::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read(1), Ok(20));
        tx.commit().unwrap();
    }
}

#[test]
fn diagnostics_include_protection_scans_and_failed_commit_without_leaking_stale_plans() {
    let store = Multiverse::init([10]);
    let mut a = registered::<1, 0>();
    let mut b = registered::<1, 0>();
    let mut c = registered::<1, 0>();
    let mut w = MultiverseWithCounters::scratch::<1, 1>();
    let first = Multiverse::begin(&store, &mut a).unwrap();
    let mut write = |value| {
        let mut tx = MultiverseWithCounters::begin(&store, &mut w).unwrap();
        tx.write(0, value).unwrap();
        let result = tx.commit();
        (result, MultiverseWithCounters::take_counters(&mut w))
    };
    // Eight slots, one stamp for the current value and one empty interval.
    assert_eq!(write(11), (Ok(()), counts(1, 0, 10)));
    let second = Multiverse::begin(&store, &mut b).unwrap();
    assert_eq!(write(12), (Ok(()), counts(1, 0, 13)));
    let third = Multiverse::begin(&store, &mut c).unwrap();
    // Three stamps for the current value, one and two for both old values.
    assert_eq!(
        write(13),
        (Err(Fault::Conflict(WriteLock)), counts(1, 0, 16))
    );
    state(&store, 6, [(6, 12)], &[2, 4, 6]);
    drop((first, second, third));
    assert_eq!(write(14), (Ok(()), counts(2, 2, 9)));
    state(&store, 8, [(8, 14)], &[]);
    assert_eq!(history(&store.cells[0]), [(2, 4, 10), (4, 6, 11)]);
    assert_eq!(
        MultiverseWithCounters::take_counters(&mut w),
        counts(0, 0, 0)
    );
}

fn publish_pair(store: &Store<2>, values: [u32; 2]) {
    let mut cx = Multiverse::scratch::<0, 2>();
    let mut tx = Multiverse::begin(store, &mut cx).unwrap();
    tx.write(0, values[0]).unwrap();
    tx.write(1, values[1]).unwrap();
    tx.commit().unwrap();
}

fn check_pair_history(store: &Store<2>, base: u32) {
    state(store, 6, [(6, base + 2), (6, base + 12)], &[]);
    for (cell, x) in store.cells.iter().zip([base, base + 10]) {
        assert_eq!(history(cell), [(2, 4, x), (4, 6, x + 1)]);
    }
}

#[test]
fn rebase_reuses_both_intervals_and_registers_a_fresh_snapshot_after_conflict() {
    let mut store = Multiverse::init([10, 20]);
    let mut a = registered::<2, 0>();
    let mut b = registered::<2, 0>();
    let mut cx = MultiverseWithCounters::scratch::<2, 0>();
    let mut stale = MultiverseWithCounters::begin(&store, &mut cx).unwrap();
    let mut first = Multiverse::begin(&store, &mut a).unwrap();
    publish_pair(&store, [11, 21]);
    let mut second = Multiverse::begin(&store, &mut b).unwrap();
    publish_pair(&store, [12, 22]);
    state(&store, 6, [(6, 12), (6, 22)], &[2, 4]);
    assert_eq!(first.read(0), Ok(10));
    assert_eq!(second.read(1), Ok(21));
    second.commit().unwrap();
    first.commit().unwrap();
    assert_eq!(stale.read(0), Err(Fault::Conflict(Read)));
    stale.abort();
    assert!(cx.versioned_next);
    check_pair_history(&store, 10);

    MultiverseWithCounters::rebase(&mut store).unwrap();
    state(&store, 2, [(2, 12), (2, 22)], &[]);
    for cell in &store.cells {
        assert_eq!(history(cell), [(0, 0, 0); HISTORY]);
    }
    let mut first = MultiverseWithCounters::begin(&store, &mut cx).unwrap();
    state(&store, 2, [(2, 12), (2, 22)], &[2]);
    publish_pair(&store, [13, 23]);
    b.versioned_next = true;
    let mut second = Multiverse::begin(&store, &mut b).unwrap();
    publish_pair(&store, [14, 24]);
    state(&store, 6, [(6, 14), (6, 24)], &[2, 4]);
    for (slot, x) in [12, 22].into_iter().enumerate() {
        assert_eq!(first.read(slot), Ok(x));
        assert_eq!(second.read(slot), Ok(x + 1));
    }
    first.commit().unwrap();
    second.commit().unwrap();
    check_pair_history(&store, 12);
    assert_eq!(
        MultiverseWithCounters::take_counters(&mut cx),
        counts(1, 4, 4)
    );
    assert!(!cx.versioned_next);
}

#[test]
fn rebase_rejects_a_writer_or_any_registration_without_touching_history() {
    static STEPS: AtomicU32 = AtomicU32::new(0);
    struct Trace;
    impl Observer for Trace {
        fn step(_: Step) {
            STEPS.fetch_add(1, SeqCst);
        }
    }

    let mut empty = Multiverse::init([]);
    Multiverse::rebase(&mut empty).unwrap();
    empty.seq.store(Version::MAX - 1, SeqCst);
    MultiverseWithCounters::rebase(&mut empty).unwrap();
    state(&empty, 2, [], &[]);

    let mut store = Multiverse::init([10, 20]);
    Multiverse::rebase(&mut store).unwrap();
    let mut a = registered::<0, 0>();
    let mut b = registered::<0, 0>();
    let first = Multiverse::begin(&store, &mut a).unwrap();
    publish_pair(&store, [11, 21]);
    let second = Multiverse::begin(&store, &mut b).unwrap();
    publish_pair(&store, [12, 22]);
    drop((first, second));
    check_pair_history(&store, 10);

    for slot in 0..=READERS {
        let mut readers = [0; READERS];
        let (seq, error) = if slot == READERS {
            store.seq.store(7, SeqCst);
            (7, RebaseError::Locked)
        } else {
            readers[slot] = 4;
            store.readers[slot].store(4, SeqCst);
            (6, RebaseError::Registered)
        };
        assert_eq!(Bounded::<Trace, Counts>::rebase(&mut store), Err(error));
        state(&store, seq, [(6, 12), (6, 22)], &readers);
        // Remove only the injected resource, then check both old intervals.
        if slot == READERS {
            store.seq.store(6, SeqCst);
        } else {
            store.readers[slot].store(0, SeqCst);
        }
        check_pair_history(&store, 10);
    }
    for _ in 0..2 {
        Bounded::<Trace, ()>::rebase(&mut store).unwrap();
        state(&store, 2, [(2, 12), (2, 22)], &[]);
        for cell in &store.cells {
            assert_eq!(history(cell), [(0, 0, 0); HISTORY]);
        }
    }
    assert_eq!(STEPS.load(SeqCst), 0);
    publish_pair(&store, [13, 23]);
    state(&store, 4, [(4, 13), (4, 23)], &[]);
}

#[test]
fn rebase_allows_multiple_cycles_at_small_and_actual_sequence_limits() {
    struct Short;
    impl Observer for Short {
        const COUNTER_LIMIT: u64 = 6;
        fn step(_: Step) {}
    }

    fn run<H: Observer>(last: Version) {
        let mut store = Multiverse::init([10]);
        let mut cx = MultiverseWithCounters::scratch::<1, 1>();
        for cycle in 0..2 {
            let value = 11 + 2 * cycle;
            let mut tx = Bounded::<H, Counts>::begin(&store, &mut cx).unwrap();
            assert_eq!(tx.read(0), Ok(value - 1));
            tx.write(0, value).unwrap();
            tx.commit().unwrap();
            state(&store, 4, [(4, value)], &[]);
            if last > 6 {
                store.seq.store(last - 2, SeqCst);
            }
            let mut tx = Bounded::<H, Counts>::begin(&store, &mut cx).unwrap();
            tx.write(0, value + 1).unwrap();
            tx.commit().unwrap();
            state(&store, last, [(last, value + 1)], &[]);
            let mut tx = Bounded::<H, Counts>::begin(&store, &mut cx).unwrap();
            tx.write(0, 99).unwrap();
            assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
            state(&store, last, [(last, value + 1)], &[]);
            assert!(!cx.versioned_next);
            assert!(cx.log.reads().is_empty() && cx.log.writes().is_empty());
            let mut tx = Bounded::<H, Counts>::begin(&store, &mut cx).unwrap();
            assert_eq!(tx.read(0), Ok(value + 1));
            tx.commit().unwrap();
            Bounded::<H, Counts>::rebase(&mut store).unwrap();
            state(&store, 2, [(2, value + 1)], &[]);
            assert_eq!(
                MultiverseWithCounters::take_counters(&mut cx),
                counts(2, 2, 16)
            );
        }
        let mut tx = Bounded::<H, Counts>::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read(0), Ok(14));
        tx.write(0, 15).unwrap();
        tx.commit().unwrap();
        state(&store, 4, [(4, 15)], &[]);
    }
    run::<Short>(6);
    run::<Native>(Version::MAX - 1);
}

#[test]
fn controlled_history_shortage_restores_even_sequence_before_exit() {
    use crate::controlled::tests::{Boundary::*, Probe, check};
    type B = crate::Controlled<Bounded<Probe, ()>, Probe>;
    let store = B::init([10]);
    let mut a = registered::<1, 0>();
    let mut b = registered::<1, 0>();
    let mut c = registered::<1, 0>();
    let first = Multiverse::begin(&store, &mut a).unwrap();
    update(&store, 0, 11);
    let second = Multiverse::begin(&store, &mut b).unwrap();
    update(&store, 0, 12);
    let third = Multiverse::begin(&store, &mut c).unwrap();
    let mut scratch = B::scratch::<0, 1>();
    let mut tx = B::begin(&store, &mut scratch).unwrap();
    tx.write(0, 13).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    // Begin, odd CAS, reader table, current stamp, two intervals, rollback.
    check(8 + READERS, &[Enter(1), Exit(8 + READERS)]);
    state(&store, 6, [(6, 12)], &[2, 4, 6]);
    drop((first, second, third));
    let mut tx = B::begin(&store, &mut scratch).unwrap();
    tx.write(0, 13).unwrap();
    tx.commit().unwrap();
    // A conflict requests a versioned begin. The first write unregisters.
    check(9 + READERS, &[Enter(5), Exit(9 + READERS)]);
    state(&store, 8, [(8, 13)], &[]);
}
