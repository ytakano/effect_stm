use super::*;
use crate::segmented_tests::{Limit, Table, maintain};
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::ConflictReason::{Read, Validation, WriteLock};

type Test<const O: bool, H = Native> = Bounded<H, Counts, O>;

fn image(store: &Store<1>, cells: &[[Cell; 2]; 2]) -> [(u32, Version, u32); 5] {
    let get = |c: &Cell| {
        (
            c.value.load(SeqCst),
            c.version.load(SeqCst),
            c.writer.load(SeqCst),
        )
    };
    [
        get(&store.cells[0]),
        get(&cells[0][0]),
        get(&cells[0][1]),
        get(&cells[1][0]),
        get(&cells[1][1]),
    ]
}

fn interleavings<const O: bool>() {
    let store = Test::<O>::init([10]);
    let cells = [[20, 30], [40, 50]].map(|s| s.map(Test::<O>::init_cell));
    let mut a = Test::<O>::scratch::<3, 3>();
    let mut b = Test::<O>::scratch::<3, 3>();
    let id = a.me;
    for i in [1, 2] {
        let mut tx = Test::<O>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
        for (slot, x) in [(4, 50), (0, 10), (1, 20)] {
            assert_eq!(tx.read(slot), Ok(x + i - 1));
            tx.write(slot, x + i).unwrap();
        }
        tx.commit().unwrap();
        assert_eq!(store.clock.load(SeqCst), 1);
    }
    let mut expected = [
        (12, 1, id),
        (22, 1, id),
        (30, 0, 0),
        (40, 0, 0),
        (52, 1, id),
    ];
    assert_eq!(image(&store, &cells), expected);

    let mut stale = Test::<O>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    assert_eq!(stale.read(4), Ok(52));
    for slot in [4, 1, 0] {
        stale.write(slot, 99).unwrap();
    }
    let mut blind = Test::<O>::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    blind.write(4, 52).unwrap();
    if O {
        // Only the writer changes. Self-lock validation must still fail.
        blind.commit().unwrap();
        expected[4].2 = b.me;
        assert_eq!(stale.commit(), Err(Fault::Conflict(Validation)));
    } else {
        assert_eq!(blind.commit(), Err(Fault::Conflict(WriteLock)));
        stale.abort();
    }
    assert_eq!(image(&store, &cells), expected);
    assert_eq!(store.clock.load(SeqCst), 2);

    // Stop after the clock sample. The competitor must restore the
    // earlier prefix locks and leave the second segment's owner alone.
    let mut held = Test::<O>::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    held.write(4, 88).unwrap();
    assert_eq!(held.prepare(), Ok(2));
    let mut partial = Test::<O>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    for slot in [4, 0, 1] {
        partial.write(slot, 77).unwrap();
    }
    assert_eq!(partial.commit(), Err(Fault::Conflict(WriteLock)));
    let mut locked = expected;
    locked[4].2 = LOCKED;
    assert_eq!(image(&store, &cells), locked);
    let mut reader = Test::<O>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    assert_eq!(reader.read(4), Err(Fault::Conflict(Read)));
    reader.abort();
    drop(held);
    assert_eq!(image(&store, &cells), expected);
    assert_eq!(store.clock.load(SeqCst), 4);

    // A read-only dependency across segments still needs validation,
    // even when the replacement has exactly the same value.
    let mut prior = Test::<O>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    assert_eq!(prior.read(4), Ok(52));
    prior.write(0, 77).unwrap();
    prior.write(1, 78).unwrap();
    let mut peer = Test::<O>::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    peer.write(4, 52).unwrap();
    peer.commit().unwrap();
    expected[4] = (52, 4, b.me);
    assert_eq!(prior.commit(), Err(Fault::Conflict(Validation)));
    assert_eq!(image(&store, &cells), expected);
    assert_eq!(store.clock.load(SeqCst), 5);
    // Now only the version changes. The original read obligation
    // survives a buffered write to the same slot under our own lock.
    let mut stale = Test::<O>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    assert_eq!(stale.read(4), Ok(52));
    stale.write(4, 99).unwrap();
    stale.write(0, 98).unwrap();
    let mut peer = Test::<O>::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
    peer.write(4, 52).unwrap();
    peer.commit().unwrap();
    expected[4].1 = 5;
    let reason = if O { Validation } else { WriteLock };
    assert_eq!(stale.commit(), Err(Fault::Conflict(reason)));
    assert_eq!(image(&store, &cells), expected);
    assert_eq!(store.clock.load(SeqCst), 6);
    let mut retry = Test::<O>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
    for slot in [4, 1, 0] {
        retry.read(slot).unwrap();
        retry.write(slot, 66).unwrap();
        expected[slot] = (66, 6, id);
    }
    retry.commit().unwrap();
    assert_eq!(image(&store, &cells), expected);
}

fn maintenance<const O: bool, H: Observer>(last: Version) {
    let mut store = Test::<O, H>::init([10]);
    let mut cells = [[20, 30], [40, 50]].map(|s| s.map(Test::<O, H>::init_cell));
    let prepared = [60, 70].map(Test::<O, H>::init_cell);
    let mut a = Test::<O, H>::scratch::<3, 3>();
    let mut b = Test::<O, H>::scratch::<1, 0>();
    let id = a.me;
    for _ in 0..2 {
        store.clock.store(last, SeqCst);
        let mut tx = Test::<O, H>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
        for slot in [4, 1, 0] {
            tx.write(slot, 55).unwrap();
        }
        tx.commit().unwrap();
        let mut peer = Test::<O, H>::begin_with_segments(&store, &mut b, Table(&cells)).unwrap();
        assert_eq!(peer.read(4), Err(Fault::Conflict(Read)));
        peer.abort();
        let expected = [
            (55, last, id),
            (55, last, id),
            (30, 0, 0),
            (40, 0, 0),
            (55, last, id),
        ];
        {
            let mut tx = Test::<O, H>::begin_with_segments(&store, &mut a, Table(&cells)).unwrap();
            for slot in [4, 1, 0] {
                assert_eq!(tx.read(slot), Ok(55));
                tx.write(slot, 99).unwrap();
            }
            assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
            assert_eq!(image(&store, &cells), expected);
        }
        for (v, w, reason) in [
            (0, LOCKED, RebaseError::Locked),
            (1, 0, RebaseError::Mismatch),
            (0, id, RebaseError::Mismatch),
        ] {
            prepared[1].version.store(v, SeqCst);
            prepared[1].writer.store(w, SeqCst);
            assert_eq!(
                maintain::<Test<O, H>, 1>(&mut store, &mut cells, &prepared),
                Err(reason)
            );
            assert_eq!(prepared[1].version.load(SeqCst), v);
            assert_eq!(prepared[1].writer.load(SeqCst), w);
            assert_eq!(image(&store, &cells), expected);
            assert_eq!(store.clock.load(SeqCst), last + 1);
        }
        prepared[1].writer.store(0, SeqCst);
        cells[1][1].writer.store(LOCKED, SeqCst);
        assert_eq!(
            maintain::<Test<O, H>, 1>(&mut store, &mut cells, &prepared),
            Err(RebaseError::Locked)
        );
        let mut locked = expected;
        locked[4].2 = LOCKED;
        assert_eq!(image(&store, &cells), locked);
        assert_eq!(store.clock.load(SeqCst), last + 1);
        cells[1][1].writer.store(id, SeqCst);
        maintain::<Test<O, H>, 1>(&mut store, &mut cells, &prepared).unwrap();
        assert_eq!(store.clock.load(SeqCst), 1);
        assert_eq!(a.me, id);
        assert_eq!(image(&store, &cells), expected.map(|(v, _, _)| (v, 0, 0)));
        assert_eq!(prepared[1].value.load(SeqCst), 70);
    }
}

#[cfg(feature = "dctl-bounded")]
#[test]
fn dctl_segmented_conflicts_and_maintenance() {
    interleavings::<false>();
    maintenance::<false, Limit<2>>(1);
    maintenance::<false, Native>(Version::MAX - 1);
}

#[cfg(feature = "dcotl-bounded")]
#[test]
fn dcotl_segmented_conflicts_and_maintenance() {
    interleavings::<true>();
    maintenance::<true, Limit<2>>(1);
    maintenance::<true, Native>(Version::MAX - 1);
}

#[test]
fn same_writer_and_low_bits_cannot_hide_a_changed_version() {
    fn run<const O: bool>(self_lock: bool) {
        const STRIDE: Version = 1 << (Version::BITS / 2);
        let mut store = Test::<O>::init([10]);
        let mut cells = [[20, 30].map(Test::<O>::init_cell)];
        let mut reader = Test::<O>::scratch::<1, 2>();
        let mut writer = Test::<O>::scratch::<0, 1>();
        let mut first = Test::<O>::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
        first.write(1, 21).unwrap();
        first.commit().unwrap();
        store.clock.store(2, SeqCst);
        let mut stale = Test::<O>::begin_with_segments(&store, &mut reader, Table(&cells)).unwrap();
        assert_eq!(stale.read(1), Ok(21));
        stale.write(0, 99).unwrap();
        if self_lock {
            stale.write(1, 99).unwrap();
        }
        // Skip unrelated conflicts. Keep both the writer and the value.
        store.clock.store(STRIDE + 1, SeqCst);
        let mut peer = Test::<O>::begin_with_segments(&store, &mut writer, Table(&cells)).unwrap();
        peer.write(1, 21).unwrap();
        peer.commit().unwrap();
        let reason = if self_lock && !O {
            WriteLock
        } else {
            Validation
        };
        assert_eq!(stale.commit(), Err(Fault::Conflict(reason)));
        assert_eq!(store.clock.load(SeqCst), STRIDE + 2);
        assert_eq!(store.cells[0].value.load(SeqCst), 10);
        assert_eq!(store.cells[0].writer.load(SeqCst), 0);
        assert_eq!(cells[0][0].value.load(SeqCst), 21);
        assert_eq!(cells[0][0].version.load(SeqCst), STRIDE + 1);
        assert_eq!(cells[0][0].writer.load(SeqCst), writer.me);
        maintain::<Test<O>, 1>(&mut store, &mut cells, &[]).unwrap();
        assert_eq!(cells[0][0].version.load(SeqCst), 0);
        assert_eq!(cells[0][0].writer.load(SeqCst), 0);
        let mut retry = Test::<O>::begin_with_segments(&store, &mut reader, Table(&cells)).unwrap();
        assert_eq!(retry.read(1), Ok(21));
        retry.write(0, 11).unwrap();
        retry.commit().unwrap();
        assert_eq!(Test::<O>::into_values(store), [11]);
        assert_eq!(cells.map(|s| s.map(Test::<O>::into_value)), [[21, 30]]);
    }
    for self_lock in [false, true] {
        #[cfg(feature = "dctl-bounded")]
        run::<false>(self_lock);
        #[cfg(feature = "dcotl-bounded")]
        run::<true>(self_lock);
    }
}
