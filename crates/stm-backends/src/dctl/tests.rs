use super::*;
use crate::atomic::Step;
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::ConflictReason::{Begin, Read, Validation, WriteLock};

fn state<const N: usize>(store: &Store<N>, clock: Version, cells: [(u32, Version, WriterId); N]) {
    assert_eq!(store.clock.load(SeqCst), clock);
    assert_eq!(
        store.cells.each_ref().map(|c| (
            c.value.load(SeqCst),
            c.version.load(SeqCst),
            c.writer.load(SeqCst)
        )),
        cells
    );
}

fn put<const N: usize>(
    store: &Store<N>,
    cx: &mut Scratch<2, 2, ()>,
    slot: usize,
    value: u32,
) -> Result<(), Fault> {
    let mut tx = Dctl::begin(store, cx)?;
    tx.write(slot, value)?;
    tx.commit()
}

#[test]
fn private_offsets_bracket_the_version_word() {
    let store = Dctl::init([0; 64]);
    let base = core::ptr::from_ref(&store).addr();
    for (i, cell) in store.cells.iter().enumerate() {
        let value = core::ptr::from_ref(&cell.value).addr() - base;
        let version = core::ptr::from_ref(&cell.version).addr() - base;
        let writer = core::ptr::from_ref(&cell.writer).addr() - base;
        assert!(value < version && version < writer);
        assert_eq!(Dctl::cell_offsets::<64>(i), Some((value, Some(writer))));
    }
    assert_eq!(Dctl::cell_offsets::<64>(usize::MAX), None);
}

#[test]
fn scratch_identity_survives_moves_but_is_never_reissued() {
    let store = Dctl::init([10]);
    state(&store, 1, [(10, 0, 0)]);
    let mut cx = Dctl::scratch();
    let id = cx.me;
    for value in [11, 12] {
        put(&store, &mut cx, 0, value).unwrap();
        state(&store, 1, [(value, 1, id)]);
    }
    let other = Dctl::init([5]);
    put(&other, &mut cx, 0, 6).unwrap();
    let mut moved = cx;
    let mut tx = Dctl::begin(&store, &mut moved).unwrap();
    assert_eq!(tx.read(0), Ok(12));
    tx.write(0, 13).unwrap();
    tx.commit().unwrap();
    state(&store, 1, [(13, 1, id)]);
    moved = Dctl::scratch();
    assert_ne!(moved.me, id);
    assert_eq!(
        put(&store, &mut moved, 0, 14),
        Err(Fault::Conflict(WriteLock))
    );
    state(&store, 2, [(13, 1, id)]);
    put(&store, &mut moved, 0, 14).unwrap();
    state(&store, 2, [(14, 2, moved.me)]);
    let mut tx = Dctl::begin(&other, &mut moved).unwrap();
    assert_eq!(tx.read(0), Err(Fault::Conflict(Read)));
    tx.abort();
    state(&other, 2, [(6, 1, id)]);
}

#[test]
fn deferred_id_allocation_handles_cas_loss_and_exhaustion() {
    static NEXT: AtomicWriter = AtomicWriter::new(9);
    struct Rival;
    impl Observer for Rival {
        fn step(step: Step) {
            if step == version::Load(9) {
                NEXT.store(10, SeqCst);
            }
        }
    }
    let store = Dctl::init([4]);
    let mut cx = Scratch::<1, 1, Counts> {
        log: Log::new(),
        me: 0,
        counts: Counts::default(),
    };
    assert!(matches!(
        store.begin::<_, _, Rival, _, false, _, ()>(&mut cx, &NEXT, ()),
        Err(Fault::Conflict(Begin))
    ));
    assert_eq!(cx.me, 0);
    state(&store, 2, [(4, 0, 0)]);
    let mut tx = store
        .begin::<_, _, Native, _, false, _, ()>(&mut cx, &NEXT, ())
        .unwrap();
    tx.write(0, 5).unwrap();
    tx.commit().unwrap();
    assert_eq!(cx.me, 10);
    state(&store, 2, [(5, 2, 10)]);
    assert_eq!(
        DctlWithCounters::take_counters(&mut cx)
            .unwrap()
            .cas_attempts,
        Some(4)
    );

    let next = AtomicWriter::new(LOCKED - 1);
    assert_eq!(allocate::<Native>(&next, &mut ()), Ok(LOCKED - 1));
    cx.me = 0;
    for _ in 0..2 {
        assert!(matches!(
            store.begin::<_, _, Native, _, false, _, ()>(&mut cx, &next, ()),
            Err(Fault::WriterIdExhausted)
        ));
        assert_eq!((cx.me, next.load(SeqCst)), (0, LOCKED));
        state(&store, 2, [(5, 2, 10)]);
    }
}

#[test]
fn partial_acquisition_and_stale_reads_restore_every_prior_stamp() {
    let store = Dctl::init([10, 20]);
    let mut a = Dctl::scratch();
    let mut b = Dctl::scratch();
    put(&store, &mut a, 0, 11).unwrap();
    let mut tx = Dctl::begin(&store, &mut a).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    put(&store, &mut b, 1, 21).unwrap();
    tx.write(1, 99).unwrap();
    tx.write(0, 98).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    state(&store, 2, [(11, 1, a.me), (21, 1, b.me)]);
    let mut tx = Dctl::begin(&store, &mut a).unwrap();
    assert_eq!(tx.read(1), Ok(21));
    tx.write(0, 98).unwrap();
    put(&store, &mut b, 1, 22).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    state(&store, 3, [(11, 1, a.me), (22, 2, b.me)]);
    let mut tx = Dctl::begin(&store, &mut a).unwrap();
    assert_eq!(tx.read(1), Ok(22));
    tx.write(1, 23).unwrap();
    tx.write(0, 12).unwrap();
    tx.commit().unwrap();
    state(&store, 3, [(12, 3, a.me), (23, 3, a.me)]);
}

#[test]
fn busy_second_lock_survives_rollback_and_guard_drop_releases_just_once() {
    static STORES: AtomicU32 = AtomicU32::new(0);
    struct Trace;
    impl Observer for Trace {
        fn step(step: Step) {
            if matches!(step, version::Store(_)) {
                STORES.fetch_add(1, SeqCst);
            }
        }
    }
    type Test = Bounded<Trace, (), false>;
    let store = Dctl::init([1, 2]);
    let mut a = Dctl::scratch();
    let mut b = Dctl::scratch::<2, 2>();
    put(&store, &mut a, 0, 5).unwrap();
    let mut holder = Test::begin(&store, &mut b).unwrap();
    holder.write(1, 8).unwrap();
    assert_eq!(holder.prepare(), Ok(1));
    let mut tx = Test::begin(&store, &mut a).unwrap();
    tx.write(1, 4).unwrap();
    tx.write(0, 3).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    state(&store, 2, [(5, 1, a.me), (2, 0, LOCKED)]);
    assert_eq!(STORES.load(SeqCst), 1);
    drop(holder);
    assert_eq!(STORES.load(SeqCst), 2);
    state(&store, 2, [(5, 1, a.me), (2, 0, 0)]);
    put(&store, &mut b, 1, 6).unwrap();
    put(&store, &mut a, 0, 7).unwrap();
    state(&store, 2, [(7, 2, a.me), (6, 2, b.me)]);
}

#[test]
fn last_tick_preserves_readability_and_further_failures_never_wrap() {
    let store = Dctl::init([1, 2]);
    store.clock.store(Version::MAX - 1, SeqCst);
    let mut a = Dctl::scratch();
    let mut b = Dctl::scratch::<2, 2>();
    put(&store, &mut a, 0, 3).unwrap();
    let mut tx = Dctl::begin(&store, &mut a).unwrap();
    assert_eq!(tx.read(0), Ok(3));
    tx.commit().unwrap();
    let mut stale = Dctl::begin(&store, &mut b).unwrap();
    let mut peer = Dctl::scratch::<1, 0>();
    let mut tx = Dctl::begin(&store, &mut peer).unwrap();
    assert_eq!(tx.read(0), Err(Fault::Conflict(Read)));
    tx.abort();
    assert_eq!(stale.read(0), Err(Fault::VersionExhausted));
    stale.abort();
    state(
        &store,
        Version::MAX,
        [(3, Version::MAX - 1, a.me), (2, 0, 0)],
    );
    let mut tx = Dctl::begin(&store, &mut b).unwrap();
    assert_eq!(tx.read(0), Ok(3));
    tx.write(1, 99).unwrap();
    tx.write(0, 99).unwrap();
    assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
    state(
        &store,
        Version::MAX,
        [(3, Version::MAX - 1, a.me), (2, 0, 0)],
    );
    let mut tx = Dctl::begin(&store, &mut b).unwrap();
    assert_eq!(tx.read(0), Ok(3));
    assert_eq!(tx.read(1), Ok(2));
    tx.commit().unwrap();
    assert_eq!(put(&store, &mut a, 0, 4), Err(Fault::VersionExhausted));
    state(
        &store,
        Version::MAX,
        [(3, Version::MAX - 1, a.me), (2, 0, 0)],
    );
}

#[test]
fn counters_include_failures_and_reset_only_when_taken() {
    let store = Dctl::init([1]);
    let mut cx = DctlWithCounters::scratch::<1, 1>();
    let mut tx = DctlWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read(0), Ok(1));
    tx.write(0, 2).unwrap();
    assert_eq!(tx.write(usize::MAX, 9), Err(Fault::OutOfBounds));
    tx.abort();
    state(&store, 1, [(1, 0, 0)]);
    put(&store, &mut Dctl::scratch(), 0, 3).unwrap();
    let mut tx = DctlWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Err(Fault::Conflict(Read)));
    tx.abort();
    let mut tx = DctlWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(3));
    tx.write(0, 4).unwrap();
    tx.commit().unwrap();
    state(&store, 2, [(4, 2, cx.me)]);
    for (cas, validations, scans) in [(2, 1, 3), (0, 0, 0)] {
        assert_eq!(
            DctlWithCounters::take_counters(&mut cx),
            Some(Counters {
                cas_attempts: Some(cas),
                validations: Some(validations),
                scanned_entries: Some(scans),
            })
        );
    }
    assert_eq!(Dctl::take_counters(&mut Dctl::scratch::<0, 0>()), None);
}

#[test]
fn last_clock_sample_survives_a_racing_tick_before_cas_or_publication() {
    const LAST: Version = Version::MAX - 1;
    static STORE: Store<2> = Store {
        clock: AtomicVersion::new(LAST),
        cells: [const {
            Cell {
                value: AtomicU32::new(5),
                version: AtomicVersion::new(0),
                writer: AtomicWriter::new(0),
            }
        }; 2],
    };
    static CLOCK_LOADS: AtomicU32 = AtomicU32::new(0);
    static RACE: AtomicU32 = AtomicU32::new(0);

    struct Rival;
    impl Observer for Rival {
        fn step(step: Step) {
            // Begin sampled LAST first. Both pre-lock versions are zero,
            // so its next occurrence is the conflict or publication clock.
            if step == version::Load(LAST) && CLOCK_LOADS.fetch_add(1, SeqCst) == 1 {
                let mut peer = Dctl::scratch::<1, 0>();
                if let Ok(mut reader) = Dctl::begin(&STORE, &mut peer) {
                    if reader.read(1) == Err(Fault::Conflict(Read)) {
                        RACE.fetch_or(1, SeqCst);
                    }
                    reader.abort();
                }
            }
            if step == version::Cas(Err(Version::MAX)) {
                RACE.fetch_or(2, SeqCst);
            }
        }
    }

    let mut cx = Dctl::scratch::<2, 2>();
    let mut holder = Dctl::scratch::<0, 1>();
    let mut locked = Dctl::begin(&STORE, &mut holder).unwrap();
    locked.write(1, 99).unwrap();
    locked.prepare().unwrap();
    let mut tx = Bounded::<Rival, (), false>::begin(&STORE, &mut cx).unwrap();
    tx.write(0, 6).unwrap();
    tx.write(1, 7).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(RACE.load(SeqCst), 3);
    state(&STORE, Version::MAX, [(5, 0, 0), (5, 0, LOCKED)]);
    drop(locked);
    let mut tx = Dctl::begin(&STORE, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(5));
    assert_eq!(tx.read(1), Ok(5));
    tx.commit().unwrap();

    // Isolated test fixture, no attempts live and both cells still initial.
    STORE.clock.store(LAST, SeqCst);
    CLOCK_LOADS.store(0, SeqCst);
    RACE.store(0, SeqCst);
    let mut tx = Bounded::<Rival, (), false>::begin(&STORE, &mut cx).unwrap();
    tx.write(0, 6).unwrap();
    tx.write(1, 7).unwrap();
    tx.commit().unwrap();
    assert_eq!(RACE.load(SeqCst), 1);
    state(&STORE, Version::MAX, [(6, LAST, cx.me), (7, LAST, cx.me)]);
    let mut peer = Dctl::scratch::<2, 0>();
    let mut tx = Dctl::begin(&STORE, &mut peer).unwrap();
    assert_eq!(tx.read(0), Ok(6));
    assert_eq!(tx.read(1), Ok(7));
    tx.commit().unwrap();
}

#[test]
fn failed_commit_counts_validation_and_both_cas_attempts() {
    let store = Dctl::init([1, 2]);
    let mut cx = DctlWithCounters::scratch::<1, 1>();
    let mut other = Dctl::scratch();
    let mut tx = DctlWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(1));
    tx.write(1, 99).unwrap();
    put(&store, &mut other, 0, 3).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    state(&store, 2, [(3, 1, other.me), (2, 0, 0)]);
    for (cas, checks, scans) in [(2, 1, 1), (0, 0, 0)] {
        assert_eq!(
            DctlWithCounters::take_counters(&mut cx),
            Some(Counters {
                cas_attempts: Some(cas),
                validations: Some(checks),
                scanned_entries: Some(scans),
            })
        );
    }
    let mut tx = DctlWithCounters::begin(&store, &mut cx).unwrap();
    tx.write(1, 98).unwrap();
    assert_eq!(tx.read(usize::MAX), Err(Fault::OutOfBounds));
    tx.abort();
    state(&store, 2, [(3, 1, other.me), (2, 0, 0)]);
    let mut tx = DctlWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(3));
    tx.write(1, 4).unwrap();
    tx.commit().unwrap();
    state(&store, 2, [(3, 1, other.me), (4, 2, cx.me)]);
}
