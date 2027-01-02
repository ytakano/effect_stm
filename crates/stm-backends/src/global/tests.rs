use super::*;
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::BranchWrites;

fn assert_idle<const N: usize, const R: usize, const W: usize>(
    store: &Store<N>,
    scratch: &Scratch<R, W>,
    completed: usize,
    values: [u32; N],
) {
    assert_eq!(scratch.acquisitions, completed);
    assert_eq!(scratch.releases, completed);
    assert!(scratch.log.reads().is_empty());
    assert!(scratch.log.writes().is_empty());
    assert_eq!(store.lock.load(SeqCst), 0);
    assert_eq!(store.cells.each_ref().map(|cell| cell.load(SeqCst)), values);
}

#[test]
fn contention_leaves_the_holder_in_control_and_other_stores_available() {
    let store = GlobalLock::init([10]);
    let other = GlobalLock::init([20]);
    let mut first = GlobalLock::scratch::<1, 1>();
    let mut second = GlobalLock::scratch::<1, 1>();
    let mut holder = GlobalLock::begin(&store, &mut first).unwrap();
    holder.write(0, 11).unwrap();
    assert!(matches!(
        GlobalLock::begin(&store, &mut second),
        Err(Fault::Conflict(ConflictReason::Begin))
    ));
    assert_eq!(store.lock.load(SeqCst), 1);
    assert_eq!(store.cells[0].load(SeqCst), 10);
    assert_eq!((second.acquisitions, second.releases), (0, 0));

    GlobalLock::begin(&other, &mut second)
        .unwrap()
        .commit()
        .unwrap();
    assert_idle(&other, &second, 1, [20]);
    holder.commit().unwrap();
    assert_idle(&store, &first, 1, [11]);
    let mut next = GlobalLock::begin(&store, &mut second).unwrap();
    assert_eq!(next.read(0), Ok(11));
    next.commit().unwrap();
    assert_idle(&store, &second, 2, [11]);
}

#[test]
fn discarded_branch_keeps_the_store_locked() {
    let store = GlobalLock::init([10]);
    let mut first = GlobalLock::scratch::<1, 1>();
    let mut second = GlobalLock::scratch::<0, 0>();
    let mut holder = GlobalLock::begin(&store, &mut first).unwrap();
    assert_eq!(holder.save_writes(&mut []), Some(0));
    holder.write(0, 11).unwrap();
    assert!(holder.restore_writes(&[]));
    assert!(matches!(
        GlobalLock::begin(&store, &mut second),
        Err(Fault::Conflict(ConflictReason::Begin))
    ));
    assert_eq!(holder.read(0), Ok(10));
    holder.commit().unwrap();
    assert_idle(&store, &first, 1, [10]);
    GlobalLock::begin(&store, &mut second).unwrap().abort();
    assert_idle(&store, &second, 1, [10]);
}

#[test]
fn dropping_a_fresh_guard_and_abandoning_writes_release_once() {
    let store = GlobalLock::init([10, 20]);
    let mut scratch = GlobalLock::scratch::<1, 2>();
    drop(GlobalLock::begin(&store, &mut scratch).unwrap());
    assert_idle(&store, &scratch, 1, [10, 20]);

    for (completed, explicit) in [(2, false), (3, true)] {
        let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(10));
        tx.write(0, 11).unwrap();
        tx.write(1, 19).unwrap();
        if explicit {
            tx.abort();
        } else {
            drop(tx);
        }
        assert_idle(&store, &scratch, completed, [10, 20]);
    }

    let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
    tx.write(1, 21).unwrap();
    tx.commit().unwrap();
    assert_idle(&store, &scratch, 4, [10, 21]);
}

#[test]
fn capacity_errors_discard_pending_writes_and_allow_immediate_reuse() {
    let store = GlobalLock::init([10, 20]);
    let mut scratch = GlobalLock::scratch::<1, 1>();
    let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    tx.write(0, 11).unwrap();
    assert_eq!(tx.read(1), Err(Fault::ReadFull));
    tx.abort();
    assert_idle(&store, &scratch, 1, [10, 20]);

    let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    assert_eq!(tx.read(1), Ok(20));
    tx.commit().unwrap();
    assert_idle(&store, &scratch, 2, [10, 20]);

    let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
    tx.write(1, 21).unwrap();
    assert_eq!(tx.write(0, 11), Err(Fault::WriteFull));
    tx.abort();
    assert_idle(&store, &scratch, 3, [10, 20]);

    let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    tx.write(0, 11).unwrap();
    tx.commit().unwrap();
    assert_idle(&store, &scratch, 4, [11, 20]);
}

#[test]
fn commit_publishes_only_the_last_write_to_each_slot() {
    let store = GlobalLock::init([10, 20]);
    let mut scratch = GlobalLock::scratch::<0, 2>();
    let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
    tx.write(1, 19).unwrap();
    tx.write(0, 11).unwrap();
    tx.write(1, u32::MAX).unwrap();
    assert_eq!(tx.read(1), Ok(u32::MAX));
    assert_eq!(store.cells[0].load(SeqCst), 10);
    assert_eq!(store.cells[1].load(SeqCst), 20);
    tx.commit().unwrap();
    assert_idle(&store, &scratch, 1, [11, u32::MAX]);
    GlobalLock::begin(&store, &mut scratch)
        .unwrap()
        .commit()
        .unwrap();
    assert_idle(&store, &scratch, 2, [11, u32::MAX]);
    assert_eq!(GlobalLock::into_values(store), [11, u32::MAX]);
}

#[test]
fn bounds_errors_take_precedence_over_capacity_and_roll_back() {
    let store = GlobalLock::init([10]);
    let mut scratch = GlobalLock::scratch::<0, 1>();
    for (completed, slot) in [(1, 1), (2, usize::MAX)] {
        let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
        tx.write(0, 11).unwrap();
        assert_eq!(tx.read(slot), Err(Fault::OutOfBounds));
        tx.abort();
        assert_idle(&store, &scratch, 2 * completed - 1, [10]);
        let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
        tx.write(0, 11).unwrap();
        assert_eq!(tx.write(slot, 12), Err(Fault::OutOfBounds));
        tx.abort();
        assert_idle(&store, &scratch, 2 * completed, [10]);
    }
    GlobalLock::begin(&store, &mut scratch)
        .unwrap()
        .commit()
        .unwrap();
    assert_idle(&store, &scratch, 5, [10]);
}

#[test]
fn a_forgotten_guard_cannot_carry_slots_into_an_empty_store() {
    let store = GlobalLock::init([10]);
    let mut scratch = GlobalLock::scratch::<0, 1>();
    let mut tx = GlobalLock::begin(&store, &mut scratch).unwrap();
    tx.write(0, 11).unwrap();
    core::mem::forget(tx);
    let empty = GlobalLock::init([]);
    assert_ne!(core::mem::size_of_val(&empty), 0);
    GlobalLock::begin(&empty, &mut scratch)
        .unwrap()
        .commit()
        .unwrap();
    assert_eq!(GlobalLock::into_values(empty), []);
    assert_eq!(GlobalLock::into_values(store), [10]);
}

#[test]
fn private_counter_offsets_match_the_store() {
    use stm_spi::Backend;
    let store = GlobalLock::init([0; 32]);
    for slot in 0..32 {
        let offset =
            core::ptr::from_ref(&store.cells[slot]).addr() - core::ptr::from_ref(&store).addr();
        assert_eq!(GlobalLock::cell_offsets::<32>(slot), Some((offset, None)));
    }
    assert_eq!(GlobalLock::cell_offsets::<32>(32), None);
    assert_eq!(GlobalLock::cell_offsets::<32>(usize::MAX), None);
}

#[test]
fn controlled_begin_failure_and_drop_each_restore_their_own_guard() {
    use crate::controlled::tests::{Boundary::*, Probe, check};
    type B = crate::Controlled<Global<Probe>, Probe>;
    let store = B::init([10]);
    let mut first = B::scratch::<0, 1>();
    let mut second = B::scratch::<1, 0>();
    let mut holder = B::begin(&store, &mut first).unwrap();
    holder.write(0, 20).unwrap();
    assert!(matches!(
        B::begin(&store, &mut second),
        Err(Fault::Conflict(ConflictReason::Begin))
    ));
    drop(holder);
    check(3, &[Enter(0), Enter(1), Exit(2), Exit(3)]);
    assert_idle(&store, &first, 1, [10]);
    let mut reader = B::begin(&store, &mut second).unwrap();
    assert_eq!(reader.read(0), Ok(10));
    reader.commit().unwrap();
    check(3, &[Enter(0), Exit(3)]);
    assert_idle(&store, &second, 1, [10]);
}

#[test]
fn the_guard_only_restricts_live_controlled_attempts() {
    use crate::controlled::tests::Probe;

    fn send<T: Send>() {}
    fn share<T: Sync>() {}
    type B = crate::Controlled<GlobalLock, Probe>;
    send::<<B as Backend>::Scratch<1, 1>>();
    send::<<B as Backend>::Store<1>>();
    share::<<B as Backend>::Store<1>>();
    send::<<GlobalLock as Backend>::Tx<'static, 1, 1, 1>>();
    share::<<GlobalLock as Backend>::Tx<'static, 1, 1, 1>>();
    send::<<crate::Controlled<GlobalLock, crate::NoControl> as Backend>::Tx<'static, 1, 1, 1>>();
}
