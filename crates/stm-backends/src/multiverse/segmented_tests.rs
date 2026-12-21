use super::*;
use crate::segmented_tests::{Limit, Table, maintain};
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::ConflictReason::{Validation, WriteLock};

type Test = MultiverseWithCounters;

fn registered() -> Scratch<5, 1, Counts> {
    let mut scratch = Test::scratch();
    scratch.versioned_next = true;
    scratch
}

fn words(cell: &Cell) -> [Version; 8] {
    let old = |v: &HistoryEntry| {
        [
            v.from.load(SeqCst),
            v.until.load(SeqCst),
            Version::from(v.value.load(SeqCst)),
        ]
    };
    let [a, b, c] = old(&cell.history[0]);
    let [d, e, f] = old(&cell.history[1]);
    [
        Version::from(cell.value.load(SeqCst)),
        cell.from.load(SeqCst),
        a,
        b,
        c,
        d,
        e,
        f,
    ]
}

fn image(
    store: &Store<1>,
    cells: &[[Cell; 2]; 2],
) -> (Version, [Version; READERS], [[Version; 8]; 5]) {
    (
        store.seq.load(SeqCst),
        store.readers.each_ref().map(|w| w.load(SeqCst)),
        [
            words(&store.cells[0]),
            words(&cells[0][0]),
            words(&cells[0][1]),
            words(&cells[1][0]),
            words(&cells[1][1]),
        ],
    )
}

#[test]
fn provisional_segment_is_unreachable_then_joins_the_common_snapshot() {
    let store = Test::init([1]);
    let cells = [[20, 30], [40, 50]].map(|s| s.map(Test::init_cell));
    let mut reader = registered();
    let mut writer = Test::scratch::<1, 3>();
    let mut old = Test::begin_with_segments(&store, &mut reader, Table(&cells[..1])).unwrap();
    assert!(old.registration.is_some());
    assert_eq!(old.read(0), Ok(1));
    assert_eq!(old.read(3), Err(Fault::OutOfBounds));
    drop(old);
    let initial = image(&store, &cells);
    assert_eq!(initial.1, [0; READERS]);
    let mut provisional = Test::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
    provisional.write(3, 49).unwrap();
    provisional.write(0, 2).unwrap();
    provisional.abort();
    assert_eq!(image(&store, &cells), initial);
    let mut retry = Test::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
    retry.write(3, 49).unwrap();
    retry.write(0, 2).unwrap();
    retry.commit().unwrap();
    assert_eq!(words(&cells[1][0]), [49, 4, 0, 0, 0, 0, 0, 0]);
    assert_eq!(words(&cells[1][1]), [50, 2, 0, 0, 0, 0, 0, 0]);

    reader.versioned_next = true;
    let mut latest = Test::begin_with_segments(&store, &mut reader, Table(&cells)).unwrap();
    assert_eq!(latest.start, 4);
    assert_eq!(latest.read(0), Ok(2));
    let mut tx = Test::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
    for slot in [4, 3, 1] {
        tx.write(slot, 99).unwrap();
    }
    tx.commit().unwrap();
    assert_eq!(words(&cells[1][0]), [99, 6, 4, 6, 49, 0, 0, 0]);
    assert_eq!(words(&cells[1][1]), [99, 6, 2, 6, 50, 0, 0, 0]);
    assert_eq!(latest.read(1), Ok(20));
    assert_eq!(latest.read(3), Ok(49));
    assert_eq!(latest.read(4), Ok(50));
    assert_eq!(latest.write(0, 7), Err(Fault::Conflict(Validation)));
    assert_eq!(image(&store, &cells).1, [0; READERS]);
    latest.abort();
    let mut fresh = Test::begin_with_segments(&store, &mut reader, Table(&cells)).unwrap();
    assert!(fresh.registration.is_some());
    assert_eq!(fresh.read(0), Ok(2));
    for slot in [4, 3, 1] {
        assert_eq!(fresh.read(slot), Ok(99));
    }
    fresh.commit().unwrap();
    assert_eq!(image(&store, &cells).1, [0; READERS]);
}

#[test]
fn last_segment_history_overflow_rolls_back_every_plan_then_reuses_history() {
    let mut store = Test::init([10]);
    let mut cells = [[20, 30], [40, 50]].map(|s| s.map(Test::init_cell));
    let mut writer = Test::scratch::<0, 3>();
    let mut a = registered();
    let mut b = registered();
    let mut c = registered();
    let mut old = Test::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    let mut tx = Test::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
    tx.write(4, 51).unwrap();
    tx.commit().unwrap();
    let mut middle = Test::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    let mut tx = Test::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
    tx.write(4, 52).unwrap();
    tx.commit().unwrap();
    let mut newest = Test::begin_with_segments(&store, &mut c, Table(&cells)).unwrap();
    let before = image(&store, &cells);
    assert_eq!(before.0, 6);
    assert_eq!(before.1, [2, 4, 6, 0, 0, 0, 0, 0]);
    assert_eq!(before.2[4], [52, 6, 2, 4, 50, 4, 6, 51]);
    let mut tx = Test::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
    for slot in [4, 1, 0] {
        tx.write(slot, 99).unwrap();
    }
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    assert!(writer.versioned_next);
    assert_eq!(image(&store, &cells), before);
    assert_eq!(old.read(4), Ok(50));
    old.commit().unwrap();

    let mut retry = Test::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
    assert!(retry.registration.is_some());
    for slot in [4, 1, 0] {
        retry.write(slot, 77).unwrap();
    }
    retry.commit().unwrap();
    assert_eq!(words(&cells[1][1]), [77, 8, 6, 8, 52, 4, 6, 51]);
    assert_eq!(middle.read(4), Ok(51));
    assert_eq!(newest.read(4), Ok(52));
    assert_eq!(middle.read(1), Ok(20));
    assert_eq!(newest.read(0), Ok(10));
    middle.abort();
    newest.commit().unwrap();

    let prepared = [60, 70].map(Test::init_cell);
    let before = image(&store, &cells);
    assert_eq!(before.0, 8);
    assert_eq!(before.1, [0; READERS]);
    let mut reject = || {
        let pending = prepared.each_ref().map(words);
        assert_eq!(
            maintain::<Test, 1>(&mut store, &mut cells, &prepared),
            Err(RebaseError::Mismatch)
        );
        assert_eq!(image(&store, &cells), before);
        assert_eq!(prepared.each_ref().map(words), pending);
    };
    for word in core::iter::once(&prepared[1].from).chain(
        prepared[1]
            .history
            .iter()
            .flat_map(|old| [&old.from, &old.until]),
    ) {
        let saved = word.swap(17, SeqCst);
        reject();
        word.store(saved, SeqCst);
    }
    for old in &prepared[1].history {
        old.value.store(17, SeqCst);
        reject();
        old.value.store(0, SeqCst);
    }
    store.readers[7].store(4, SeqCst);
    let rejected = image(&store, &cells);
    assert_eq!(
        maintain::<Test, 1>(&mut store, &mut cells, &prepared),
        Err(RebaseError::Registered)
    );
    assert_eq!(image(&store, &cells), rejected);
    store.readers[7].store(0, SeqCst);
    store.seq.store(9, SeqCst);
    let odd = image(&store, &cells);
    assert_eq!(
        maintain::<Test, 1>(&mut store, &mut cells, &prepared),
        Err(RebaseError::Locked)
    );
    assert_eq!(image(&store, &cells), odd);
    store.seq.store(8, SeqCst);
    maintain::<Test, 1>(&mut store, &mut cells, &prepared).unwrap();
    assert_eq!(
        image(&store, &cells),
        (
            2,
            [0; READERS],
            [77u32, 77, 30, 40, 77].map(|v| [Version::from(v), 2, 0, 0, 0, 0, 0, 0])
        )
    );
    a.versioned_next = true;
    let mut same_stamp = Test::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    let mut tx = Test::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
    for slot in [4, 1, 0] {
        tx.write(slot, 88).unwrap();
    }
    tx.commit().unwrap();
    for slot in [4, 1, 0] {
        assert_eq!(same_stamp.read(slot), Ok(77));
    }
    same_stamp.commit().unwrap();
    assert_eq!(words(&cells[1][1]), [88, 4, 2, 4, 77, 0, 0, 0]);
}

#[test]
fn final_publication_and_saturation_preserve_old_values_until_rebase() {
    fn run<H: Observer>(last: Version) {
        type B<H> = Bounded<H, Counts>;
        let mut store = B::<H>::init([10]);
        let mut cells = [[20, 30], [40, 50]].map(|s| s.map(B::<H>::init_cell));
        let mut cx = B::<H>::scratch::<3, 3>();
        let mut reader = registered();
        for i in 0..2 {
            store.seq.store(last, SeqCst);
            reader.versioned_next = true;
            let mut old = B::<H>::begin_with_segments(&store, &mut reader, Table(&cells)).unwrap();
            let mut tx = B::<H>::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
            for slot in [4, 1, 0] {
                tx.write(slot, 77 + i).unwrap();
            }
            tx.commit().unwrap();
            let before = image(&store, &cells);
            assert_eq!(before.0, last + 2);
            let mut tx = B::<H>::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
            for slot in [4, 1, 0] {
                assert_eq!(tx.read(slot), Ok(77 + i));
                tx.write(slot, 99).unwrap();
            }
            assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
            assert_eq!(image(&store, &cells), before);
            assert_eq!(old.read(4), Ok(if i == 0 { 50 } else { 77 }));
            old.commit().unwrap();
            maintain::<B<H>, 1>(&mut store, &mut cells, &[]).unwrap();
            assert_eq!(
                image(&store, &cells),
                (
                    2,
                    [0; READERS],
                    [77 + i, 77 + i, 30, 40, 77 + i].map(|v| [
                        Version::from(v),
                        2,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0
                    ])
                )
            );
        }
    }
    run::<Native>(Version::MAX - 3);
    run::<Limit<4>>(2);
}

#[test]
fn equal_low_bits_select_distinct_history_intervals() {
    const STRIDE: Version = 1 << (Version::BITS / 2);
    let mut store = Test::init([10]);
    let mut cells = [[20, 30].map(Test::init_cell)];
    let mut a = registered();
    let mut b = registered();
    let mut writer = Test::scratch::<0, 2>();
    let mut first = Test::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    // Skip unrelated updates, then replace both cells at STRIDE + START.
    store.seq.store(STRIDE, SeqCst);
    let publish = |cx: &mut Scratch<0, 2, Counts>, delta: u32| {
        let mut tx = Test::begin_with_segments(&store, cx, Table(&cells)).unwrap();
        tx.write(0, 10 + delta).unwrap();
        tx.write(1, 20 + delta).unwrap();
        tx.commit().unwrap();
    };
    publish(&mut writer, 1);
    let mut second = Test::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    assert_eq!(store.readers[0].load(SeqCst), START);
    assert_eq!(store.readers[1].load(SeqCst), STRIDE + START);
    publish(&mut writer, 2);
    assert_eq!(
        words(&cells[0][0]),
        [
            22,
            STRIDE + 4,
            2,
            STRIDE + 2,
            20,
            STRIDE + 2,
            STRIDE + 4,
            21
        ]
    );
    for (slot, value) in [(0, 10), (1, 20)] {
        assert_eq!(first.read(slot), Ok(value));
        assert_eq!(second.read(slot), Ok(value + 1));
    }
    first.commit().unwrap();
    second.commit().unwrap();
    maintain::<Test, 1>(&mut store, &mut cells, &[]).unwrap();
    assert_eq!(words(&cells[0][0]), [22, START, 0, 0, 0, 0, 0, 0]);
    a.versioned_next = true;
    let mut fresh = Test::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    assert_eq!(fresh.start, START);
    assert_eq!(fresh.read(0), Ok(12));
    assert_eq!(fresh.read(1), Ok(22));
    fresh.commit().unwrap();
}
