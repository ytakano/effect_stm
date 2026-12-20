use super::*;
use crate::atomic::Step;
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::ConflictReason::{Begin, Read, WriteLock};

fn state<const N: usize>(store: &Store<N>, clock: u32, active: u32, cells: [(u32, u32, u32); N]) {
    assert_eq!(store.active.load(SeqCst), active);
    assert_eq!(store.clock.load(SeqCst), clock);
    assert!(store.announced.iter().all(|rank| rank.load(SeqCst) == 0));
    assert_eq!(
        store.cells.each_ref().map(|cell| (
            cell.value.load(SeqCst),
            cell.readers.load(SeqCst),
            cell.writer.load(SeqCst)
        )),
        cells
    );
}

fn counts(cas: u64, entries: u64) -> Option<Counters> {
    Some(Counters {
        cas_attempts: Some(cas),
        validations: Some(0),
        scanned_entries: Some(entries),
    })
}

#[test]
fn private_cell_offsets_include_the_reader_mask() {
    let store = TwoPlsf::init([0; 33]);
    let base = core::ptr::from_ref(&store).addr();
    for (i, cell) in store.cells.iter().enumerate() {
        let value = core::ptr::from_ref(&cell.value).addr() - base;
        let readers = core::ptr::from_ref(&cell.readers).addr() - base;
        let writer = core::ptr::from_ref(&cell.writer).addr() - base;
        assert!(value < readers && readers < writer);
        assert_eq!(TwoPlsf::cell_offsets::<33>(i), Some((value, Some(writer))));
    }
    assert_eq!(TwoPlsf::cell_offsets::<33>(usize::MAX), None);
}

#[test]
fn all_readers_coexist_and_the_last_bit_can_be_reused_after_drop() {
    let store = TwoPlsf::init([8]);
    let mut workers = [(); SLOTS].map(|_| TwoPlsf::scratch::<1, 0>());
    let mut readers = workers.each_mut().map(|cx| {
        let mut tx = TwoPlsf::begin(&store, cx).unwrap();
        assert_eq!(tx.read(0), Ok(8));
        assert_eq!(tx.read(0), Ok(8));
        Some(tx)
    });
    let mut cx = TwoPlsfWithCounters::scratch::<1, 1>();
    assert!(matches!(
        TwoPlsfWithCounters::begin(&store, &mut cx),
        Err(Fault::Conflict(Begin))
    ));
    assert_eq!(TwoPlsfWithCounters::take_counters(&mut cx), counts(0, 0));
    state(&store, 1, u32::MAX, [(8, u32::MAX, 0)]);
    drop(readers[31].take());
    state(&store, 1, u32::MAX >> 1, [(8, u32::MAX >> 1, 0)]);
    let mut tx = TwoPlsfWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.worker.bit, 1 << 31);
    assert_eq!(tx.read(0), Ok(8));
    tx.write(0, 9).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    // Admission, upgrade and priority CAS. Every other reader is unranked.
    assert_eq!(
        TwoPlsfWithCounters::take_counters(&mut cx),
        counts(3, 31 * POLLS as u64)
    );
    state(&store, 2, u32::MAX >> 1, [(8, u32::MAX >> 1, 0)]);
    drop(readers);
    state(&store, 2, 0, [(8, 0, 0)]);
    let mut tx = TwoPlsfWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(8));
    tx.write(0, 9).unwrap();
    tx.commit().unwrap();
    state(&store, 2, 0, [(9, 0, 0)]);
}

#[test]
fn failed_upgrade_keeps_its_read_bit_and_releases_the_write_prefix_once() {
    static CLEARS: AtomicU32 = AtomicU32::new(0);
    static RELEASES: AtomicU32 = AtomicU32::new(0);
    struct Trace;
    impl Observer for Trace {
        fn step(step: Step) {
            match step {
                Step::FetchAnd(_) => {
                    CLEARS.fetch_add(1, SeqCst);
                }
                Step::Store(0) => {
                    RELEASES.fetch_add(1, SeqCst);
                }
                _ => {}
            }
        }
    }
    type Test = Bounded<Trace, ()>;
    let store = Test::init([10, 20]);
    let mut a = Test::scratch::<1, 2>();
    let mut b = TwoPlsf::scratch::<1, 1>();
    let mut reader = TwoPlsf::begin(&store, &mut b).unwrap();
    assert_eq!(reader.read(1), Ok(20));
    let mut tx = Test::begin(&store, &mut a).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    tx.write(1, 99).unwrap();
    tx.write(0, 98).unwrap();
    assert_eq!(tx.prepare(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(store.cells[0].writer.load(SeqCst), 2);
    assert_eq!(store.cells[1].writer.load(SeqCst), 0);
    assert_eq!(store.cells[1].readers.load(SeqCst), 3);
    assert_eq!(store.announced[1].load(SeqCst), 1);
    assert_eq!(CLEARS.load(SeqCst), 0);
    tx.abort();
    state(&store, 2, 1, [(10, 0, 0), (20, 1, 0)]);
    // Own read bit and admission, two writers and the announcement.
    assert_eq!((CLEARS.load(SeqCst), RELEASES.load(SeqCst)), (2, 3));
    reader.commit().unwrap();
    let mut tx = Test::begin(&store, &mut a).unwrap();
    tx.write(1, 21).unwrap();
    tx.write(0, 11).unwrap();
    tx.commit().unwrap();
    state(&store, 2, 0, [(11, 0, 0), (21, 0, 0)]);
    assert_eq!((CLEARS.load(SeqCst), RELEASES.load(SeqCst)), (3, 5));
}

#[test]
fn stopped_writer_bounds_reader_and_writer_waits_and_drops_all_registrations() {
    let store = TwoPlsf::init([10, 20]);
    let mut a = TwoPlsf::scratch::<0, 1>();
    let mut b = TwoPlsfWithCounters::scratch::<1, 2>();
    let mut holder = TwoPlsf::begin(&store, &mut a).unwrap();
    holder.write(1, 55).unwrap();
    holder.prepare().unwrap();
    let mut tx = TwoPlsfWithCounters::begin(&store, &mut b).unwrap();
    tx.write(0, 99).unwrap();
    tx.write(1, 98).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    // Admission, uncontested first cell, five attempts on the second,
    // one rank. A duplicate lookup and four priority checks.
    assert_eq!(TwoPlsfWithCounters::take_counters(&mut b), counts(8, 5));
    state(&store, 2, 1, [(10, 0, 0), (20, 0, 1)]);
    let mut tx = TwoPlsfWithCounters::begin(&store, &mut b).unwrap();
    assert_eq!(tx.read(1), Err(Fault::Conflict(Read)));
    assert_eq!(tx.worker.priority, 2);
    assert_eq!(store.cells[1].readers.load(SeqCst), 0);
    drop(tx);
    assert_eq!(TwoPlsfWithCounters::take_counters(&mut b), counts(2, 4));
    assert_eq!(TwoPlsfWithCounters::take_counters(&mut b), counts(0, 0));
    state(&store, 3, 1, [(10, 0, 0), (20, 0, 1)]);
    drop(holder);
    state(&store, 3, 0, [(10, 0, 0), (20, 0, 0)]);
    let mut tx = TwoPlsfWithCounters::begin(&store, &mut b).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    tx.write(1, 21).unwrap();
    tx.commit().unwrap();
    state(&store, 3, 0, [(10, 0, 0), (21, 0, 0)]);
}

#[test]
fn final_priority_exhaustion_unwinds_a_provisional_writer_and_an_earlier_lock() {
    let store = TwoPlsf::init([10, 20]);
    store.clock.store(u32::MAX - 1, SeqCst);
    let mut a = TwoPlsf::scratch::<1, 1>();
    let mut b = TwoPlsf::scratch::<1, 2>();
    let mut holder = TwoPlsf::begin(&store, &mut a).unwrap();
    assert_eq!(holder.read(1), Ok(20));
    for error in [Fault::Conflict(WriteLock), Fault::VersionExhausted] {
        let mut tx = TwoPlsf::begin(&store, &mut b).unwrap();
        tx.write(1, 99).unwrap();
        tx.write(0, 98).unwrap();
        assert_eq!(tx.commit(), Err(error));
        state(&store, u32::MAX, 1, [(10, 0, 0), (20, 1, 0)]);
    }
    holder.write(1, 22).unwrap();
    holder.prepare().unwrap();
    let mut tx = TwoPlsf::begin(&store, &mut b).unwrap();
    assert_eq!(tx.read(1), Err(Fault::VersionExhausted));
    tx.abort();
    state(&store, u32::MAX, 1, [(10, 0, 0), (20, 1, 1)]);
    drop(holder);
    // Uncontended requests never need the conflict clock.
    let mut tx = TwoPlsf::begin(&store, &mut b).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    tx.write(0, 11).unwrap();
    tx.commit().unwrap();
    state(&store, u32::MAX, 0, [(11, 0, 0), (20, 0, 0)]);
}

#[test]
fn bounds_capacity_and_abort_never_transfer_bits_between_stores() {
    let store = TwoPlsf::init([10, 20]);
    let mut cx = TwoPlsf::scratch::<1, 1>();
    for (slot, error) in [(1, Fault::ReadFull), (usize::MAX, Fault::OutOfBounds)] {
        let mut tx = TwoPlsf::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read(0), Ok(10));
        tx.write(0, 99).unwrap();
        assert_eq!(tx.read(slot), Err(error));
        tx.abort();
        state(&store, 1, 0, [(10, 0, 0), (20, 0, 0)]);
    }
    let mut tx = TwoPlsf::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    assert_eq!(tx.write(2, 99), Err(Fault::OutOfBounds));
    drop(tx);
    state(&store, 1, 0, [(10, 0, 0), (20, 0, 0)]);
    let empty = TwoPlsf::init([]);
    TwoPlsf::begin(&empty, &mut cx).unwrap().commit().unwrap();
    state(&empty, 1, 0, []);
}

#[test]
fn lost_admission_and_priority_cas_are_bounded_and_allow_immediate_reuse() {
    static STORE: Store<1> = Store {
        cells: [Cell {
            value: AtomicU32::new(8),
            readers: AtomicU32::new(0),
            writer: AtomicU32::new(0),
        }],
        active: AtomicU32::new(0),
        clock: AtomicU32::new(10),
        announced: [const { AtomicU32::new(0) }; SLOTS],
    };
    struct AdmissionRace;
    impl Observer for AdmissionRace {
        fn step(step: Step) {
            // A competing worker enters and exits between our loads and CAS.
            if let Step::Load(used) = step {
                STORE.active.store(used ^ 1, SeqCst);
            }
        }
    }
    struct PriorityRace;
    impl Observer for PriorityRace {
        fn step(step: Step) {
            if matches!(step, Step::Load(10 | 11)) {
                STORE.clock.fetch_add(1, SeqCst);
            }
        }
    }
    let mut cx = TwoPlsfWithCounters::scratch::<1, 1>();
    assert!(matches!(
        Bounded::<AdmissionRace, Counts>::begin(&STORE, &mut cx),
        Err(Fault::Conflict(Begin))
    ));
    assert_eq!(TwoPlsfWithCounters::take_counters(&mut cx), counts(4, 0));
    state(&STORE, 10, 0, [(8, 0, 0)]);
    let mut other = TwoPlsf::scratch::<0, 1>();
    let mut holder = TwoPlsf::begin(&STORE, &mut other).unwrap();
    holder.write(0, 99).unwrap();
    holder.prepare().unwrap();
    let mut tx = Bounded::<PriorityRace, Counts>::begin(&STORE, &mut cx).unwrap();
    assert_eq!(tx.read(0), Err(Fault::Conflict(Read)));
    tx.abort();
    assert_eq!(TwoPlsfWithCounters::take_counters(&mut cx), counts(3, 0));
    state(&STORE, 12, 1, [(8, 0, 1)]);
    drop(holder);
    let mut tx = TwoPlsfWithCounters::begin(&STORE, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(8));
    tx.write(0, 9).unwrap();
    tx.commit().unwrap();
    state(&STORE, 12, 0, [(9, 0, 0)]);
}

#[test]
fn one_rank_covers_two_waits_and_forces_a_younger_writer_to_stop_early() {
    // Two writers already hold different cells. They release after the
    // reader encounters them, one before each successful poll.
    const fn held(writer: u32) -> Cell {
        Cell {
            value: AtomicU32::new(8),
            readers: AtomicU32::new(0),
            writer: AtomicU32::new(writer),
        }
    }
    static STORE: Store<2> = Store {
        cells: [held(2), held(4)],
        active: AtomicU32::new(6),
        clock: AtomicU32::new(1),
        announced: [const { AtomicU32::new(0) }; SLOTS],
    };
    struct Depart;
    impl Observer for Depart {
        fn step(step: Step) {
            let (index, bit) = match step {
                Step::Store(1) => (0, 2),
                Step::Load(4) => (1, 4),
                _ => return,
            };
            STORE.cells[index].writer.store(0, SeqCst);
            STORE.active.fetch_and(!bit, SeqCst);
        }
    }
    let mut a = TwoPlsfWithCounters::scratch::<2, 0>();
    let mut b = TwoPlsfWithCounters::scratch::<0, 1>();
    let mut older = Bounded::<Depart, Counts>::begin(&STORE, &mut a).unwrap();
    assert_eq!(older.read(0), Ok(8));
    assert_eq!(older.read(1), Ok(8));
    assert_eq!(older.worker.priority, 1);
    assert_eq!(STORE.clock.load(SeqCst), 2);
    let mut younger = TwoPlsfWithCounters::begin(&STORE, &mut b).unwrap();
    younger.write(1, 99).unwrap();
    assert_eq!(younger.commit(), Err(Fault::Conflict(WriteLock)));
    // Only a single priority scan instead of waiting for the full bound.
    assert_eq!(TwoPlsfWithCounters::take_counters(&mut b), counts(3, 1));
    assert_eq!(STORE.announced[0].load(SeqCst), 1);
    older.commit().unwrap();
    state(&STORE, 3, 0, [(8, 0, 0), (8, 0, 0)]);
    let mut next = TwoPlsfWithCounters::begin(&STORE, &mut b).unwrap();
    assert_eq!(next.worker.priority, 0);
    next.write(1, 9).unwrap();
    next.commit().unwrap();
    state(&STORE, 3, 0, [(8, 0, 0), (9, 0, 0)]);
}

#[test]
fn recycled_reader_bit_does_not_inherit_an_older_priority() {
    // Slot zero holds a read lock with rank 41. The first contender gets
    // rank 42, the second gets 43, and the replacement reader gets 44.
    static STORE: Store<1> = Store {
        cells: [Cell {
            value: AtomicU32::new(8),
            readers: AtomicU32::new(1),
            writer: AtomicU32::new(0),
        }],
        active: AtomicU32::new(1),
        clock: AtomicU32::new(42),
        announced: [const { AtomicU32::new(0) }; SLOTS],
    };
    static RECHECKS: AtomicU32 = AtomicU32::new(0);

    fn depart() {
        STORE.cells[0].readers.fetch_and(!1, SeqCst);
        STORE.announced[0].store(0, SeqCst);
        STORE.active.fetch_and(!1, SeqCst);
    }

    struct Recycle;
    impl Observer for Recycle {
        fn step(step: Step) {
            match step {
                Step::Load(41) => {
                    // Between sampling the old rank and verifying the bit,
                    // model the reader leaving and a new reader arriving.
                    depart();
                    STORE.active.fetch_or(1, SeqCst);
                    STORE.cells[0].readers.fetch_or(1, SeqCst);
                    let rank = STORE.clock.fetch_add(1, SeqCst);
                    STORE.announced[0].store(rank, SeqCst);
                }
                Step::Load(44) => {
                    // The new reader loses to the writer and withdraws.
                    RECHECKS.fetch_add(1, SeqCst);
                    depart();
                }
                _ => {}
            }
        }
    }

    STORE.announced[0].store(41, SeqCst);
    let mut cx = TwoPlsfWithCounters::scratch::<1, 1>();
    let mut tx = TwoPlsfWithCounters::begin(&STORE, &mut cx).unwrap();
    tx.write(0, 99).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(TwoPlsfWithCounters::take_counters(&mut cx), counts(3, 1));
    assert_eq!(STORE.active.load(SeqCst), 1);
    assert_eq!(STORE.cells[0].readers.load(SeqCst), 1);
    assert_eq!(STORE.cells[0].writer.load(SeqCst), 0);
    assert_eq!(STORE.cells[0].value.load(SeqCst), 8);
    assert_eq!(STORE.announced[0].load(SeqCst), 41);

    let mut tx = Bounded::<Recycle, Counts>::begin(&STORE, &mut cx).unwrap();
    tx.write(0, 9).unwrap();
    tx.commit().unwrap();
    // A single peer scan proves the new rank was read during confirmation,
    // before the next poll, while the reader bit was still set.
    assert_eq!(RECHECKS.load(SeqCst), 1);
    assert_eq!(TwoPlsfWithCounters::take_counters(&mut cx), counts(3, 1));
    state(&STORE, 45, 0, [(9, 0, 0)]);
    let mut tx = TwoPlsfWithCounters::begin(&STORE, &mut cx).unwrap();
    assert_eq!(tx.worker.bit, 1);
    assert_eq!(tx.read(0), Ok(9));
    tx.commit().unwrap();
    state(&STORE, 45, 0, [(9, 0, 0)]);
}
