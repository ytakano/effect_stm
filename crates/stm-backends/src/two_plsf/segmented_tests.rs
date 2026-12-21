use super::*;
use crate::segmented_tests::{Limit, Table, maintain};
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::ConflictReason::{Read, WriteLock};

type Test = TwoPlsfWithCounters;

fn image(
    store: &Store<1>,
    cells: &[[Cell; 2]; 2],
) -> ((Version, u32), [Version; SLOTS], [[u32; 3]; 5]) {
    let get = |c: &Cell| {
        [
            c.value.load(SeqCst),
            c.readers.load(SeqCst),
            c.writer.load(SeqCst),
        ]
    };
    (
        (store.clock.load(SeqCst), store.active.load(SeqCst)),
        store.announced.each_ref().map(|w| w.load(SeqCst)),
        [
            get(&store.cells[0]),
            get(&cells[0][0]),
            get(&cells[0][1]),
            get(&cells[1][0]),
            get(&cells[1][1]),
        ],
    )
}

#[test]
fn partial_upgrade_keeps_read_rights_and_releases_all_claims_on_drop() {
    let store = Test::init([10]);
    let cells = [[20, 30], [40, 50]].map(|s| s.map(Test::init_cell));
    let mut a = Test::scratch::<2, 3>();
    let mut b = Test::scratch::<2, 3>();
    let mut c = Test::scratch::<2, 3>();
    let mut holder = Test::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    assert_eq!(holder.read(4), Ok(50));
    let mut upgrade = Test::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    assert_eq!(upgrade.read(4), Ok(50));
    assert_eq!(upgrade.read(2), Ok(30));
    for slot in [4, 1, 0] {
        upgrade.write(slot, 99).unwrap();
    }
    assert_eq!(upgrade.prepare(), Err(Fault::Conflict(WriteLock)));
    let mut ranks = [0; SLOTS];
    ranks[1] = 1;
    let locked = [[10, 0, 2], [20, 0, 2], [30, 2, 0], [40, 0, 0], [50, 3, 0]];
    assert_eq!(image(&store, &cells), ((2, 3), ranks, locked));
    assert_eq!(holder.read(4), Ok(50));

    // A failed fresh read must clear only its own bit. The earlier
    // reader on a different segment remains protected until abort.
    let mut reader = Test::begin_with_segments(&store, &mut c, Table(&cells)).unwrap();
    assert_eq!(reader.read(4), Ok(50));
    assert_eq!(reader.read(1), Err(Fault::Conflict(Read)));
    assert_eq!(cells[0][0].readers.load(SeqCst), 0);
    assert_eq!(cells[1][1].readers.load(SeqCst), 7);
    reader.abort();
    assert_eq!(image(&store, &cells), ((3, 3), ranks, locked));

    // The next contender must see the older rank on another segment.
    let mut younger = Test::begin_with_segments(&store, &mut c, Table(&cells)).unwrap();
    assert_eq!(younger.worker.priority, 0);
    younger.write(2, 88).unwrap();
    assert_eq!(younger.commit(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(image(&store, &cells), ((4, 3), ranks, locked));
    drop(upgrade);
    holder.commit().unwrap();
    assert_eq!(
        image(&store, &cells),
        (
            (4, 0),
            [0; SLOTS],
            [[10, 0, 0], [20, 0, 0], [30, 0, 0], [40, 0, 0], [50, 0, 0]]
        )
    );
    let mut retry = Test::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    assert_eq!((retry.worker.bit, retry.worker.priority), (1, 0));
    assert_eq!(retry.read(4), Ok(50));
    assert_eq!(retry.read(2), Ok(30));
    for slot in [4, 1, 0] {
        retry.write(slot, 77).unwrap();
    }
    retry.commit().unwrap();
    assert_eq!(
        image(&store, &cells),
        (
            (4, 0),
            [0; SLOTS],
            [[77, 0, 0], [77, 0, 0], [30, 0, 0], [40, 0, 0], [77, 0, 0]]
        )
    );
}

#[test]
fn last_priority_and_maintenance_check_all_segments_and_registrations() {
    cycles::<Native>(Version::MAX - 1);
    cycles::<Limit<2>>(1);
}

fn cycles<H: Observer>(last: Version) {
    type BackendFor<H> = Bounded<H, Counts>;
    let mut store = BackendFor::<H>::init([10]);
    let mut cells = [[20, 30], [40, 50]].map(|s| s.map(BackendFor::<H>::init_cell));
    let prepared = [60, 70].map(BackendFor::<H>::init_cell);
    let mut a = BackendFor::<H>::scratch::<1, 0>();
    let mut b = BackendFor::<H>::scratch::<1, 3>();
    let mut blind = BackendFor::<H>::scratch::<0, 3>();
    let mut values = [[10, 0, 0], [20, 0, 0], [30, 0, 0], [40, 0, 0], [50, 0, 0]];
    for (i, rank) in [last, 1].into_iter().enumerate() {
        if rank != 1 {
            store.clock.store(rank, SeqCst);
        }
        let mut holder =
            BackendFor::<H>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
        assert_eq!(holder.read(4), Ok(50));
        let mut attempt =
            BackendFor::<H>::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
        for slot in [4, 1, 0] {
            attempt.write(slot, 99).unwrap();
        }
        assert_eq!(attempt.prepare(), Err(Fault::Conflict(WriteLock)));
        assert_eq!(store.announced[1].load(SeqCst), rank);
        attempt.abort();
        if rank == last {
            let mut tx =
                BackendFor::<H>::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
            assert_eq!(tx.read(4), Ok(50));
            for slot in [4, 1, 0] {
                tx.write(slot, 88).unwrap();
            }
            assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        }
        drop(holder);
        assert_eq!(image(&store, &cells), ((rank + 1, 0), [0; SLOTS], values));
        // An uncontended blind write needs neither a rank nor a reader
        // destination, even at the priority ceiling with R = 0.
        let mut tx =
            BackendFor::<H>::begin_with_segments(&store, &mut blind, Table(&cells)).unwrap();
        for slot in [3, 1, 0] {
            let value = 70 + i as u32;
            tx.write(slot, value).unwrap();
            values[slot][0] = value;
        }
        tx.commit().unwrap();
        let clean = ((rank + 1, 0), [0; SLOTS], values);
        assert_eq!(image(&store, &cells), clean);
        for word in [&prepared[1].writer, &prepared[1].readers] {
            word.store(1, SeqCst);
            assert_eq!(
                maintain::<BackendFor<H>, 1>(&mut store, &mut cells, &prepared),
                Err(RebaseError::Locked)
            );
            assert_eq!(image(&store, &cells), clean);
            assert_eq!(word.load(SeqCst), 1);
            word.store(0, SeqCst);
        }
        for i in 0..4 {
            let target = |s: &Store<1>, c: &[[Cell; 2]; 2], v| match i {
                0 => s.active.store(v, SeqCst),
                1 => s.announced[31].store(Version::from(v), SeqCst),
                2 => c[1][1].readers.store(v, SeqCst),
                _ => c[1][1].writer.store(v, SeqCst),
            };
            target(&store, &cells, 1);
            let before = image(&store, &cells);
            let error = if i < 2 {
                RebaseError::Registered
            } else {
                RebaseError::Locked
            };
            assert_eq!(
                maintain::<BackendFor<H>, 1>(&mut store, &mut cells, &prepared),
                Err(error)
            );
            assert_eq!(image(&store, &cells), before);
            target(&store, &cells, 0);
        }
        maintain::<BackendFor<H>, 1>(&mut store, &mut cells, &prepared).unwrap();
        assert_eq!(image(&store, &cells), ((1, 0), clean.1, clean.2));
    }
}

#[test]
fn ranks_with_identical_low_bits_still_have_an_older_peer() {
    const STRIDE: Version = 1 << (Version::BITS / 2);
    let mut store = Test::init([10]);
    let mut cells = [[20, 30].map(Test::init_cell)];
    let mut a = Test::scratch::<1, 0>();
    let mut b = Test::scratch::<0, 1>();
    let mut older = Test::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    assert_eq!(older.read(1), Ok(20));
    older.worker.rank(Read, &mut ()).unwrap();
    // Skip disjoint conflicts while this reader keeps its first rank.
    store.clock.store(STRIDE + 1, SeqCst);
    let mut younger = Test::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    younger.write(1, 99).unwrap();
    assert_eq!(younger.prepare(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(older.worker.priority, 1);
    assert_eq!(younger.worker.priority, STRIDE + 1);
    assert_eq!(store.announced[0].load(SeqCst), 1);
    assert_eq!(store.announced[1].load(SeqCst), STRIDE + 1);
    younger.abort();
    // The older reader ends polling on the first check.
    assert_eq!(
        Test::take_counters(&mut b).unwrap().scanned_entries,
        Some(1)
    );
    older.commit().unwrap();
    assert_eq!(store.active.load(SeqCst), 0);
    assert_eq!(
        store.announced.each_ref().map(|w| w.load(SeqCst)),
        [0; SLOTS]
    );
    maintain::<Test, 1>(&mut store, &mut cells, &[]).unwrap();
    let mut retry = Test::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    assert_eq!(retry.worker.priority, 0);
    retry.write(1, 21).unwrap();
    retry.commit().unwrap();
    assert_eq!(cells.map(|s| s.map(Test::into_value)), [[21, 30]]);
}
