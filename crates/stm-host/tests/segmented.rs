#![forbid(unsafe_code)]

use stm_backends::{GlobalLock, Norec, NorecWithCounters, Tl2, Tl2WithCounters};
use stm_host::{BindError, InitError, Store};
use stm_spi::{
    Attempt, Backend, BeginError, ConflictReason, Fault, SegmentedBackend, SegmentedStore,
};

type Example<B> = Store<B, 1, 3>;
const BUSY: BeginError = BeginError::Fault(Fault::Conflict(ConflictReason::Begin));

fn example<B: SegmentedBackend>() -> Example<B> {
    Store::try_new([10], 2, &[&[20, 30], &[40, 50]]).unwrap()
}

fn check<B: SegmentedBackend>(db: &Example<B>, expected: [u32; 5]) {
    let mut cx = B::scratch::<5, 0>();
    let mut tx = db.begin_exclusive(&mut cx).unwrap();
    for (slot, value) in expected.into_iter().enumerate() {
        assert_eq!(tx.read(slot), Ok(value));
    }
    tx.commit().unwrap();
}

fn commit_abort_reuse<B: SegmentedBackend>() {
    let db = example::<B>();
    let root = db.bind(db.fixed(0).unwrap()).unwrap();
    let left = db.bind(db.segment(0, 1).unwrap()).unwrap();
    let right = db.bind(db.segment(1, 0).unwrap()).unwrap();
    assert_eq!([root, left, right], [0, 2, 3]);
    let mut cx = B::scratch::<1, 3>();
    for explicit in [true, false] {
        let mut tx = db.begin(&mut cx).unwrap();
        tx.write(left, 31).unwrap();
        assert_eq!(tx.read(left), Ok(31));
        assert_eq!(tx.read(right), Ok(40));
        if explicit {
            tx.abort();
        } else {
            drop(tx);
        }
        check(&db, [10, 20, 30, 40, 50]);
    }

    let mut tx = db.begin(&mut cx).unwrap();
    tx.write(right, 39).unwrap();
    tx.write(root, 11).unwrap();
    tx.write(left, 31).unwrap();
    tx.write(right, 38).unwrap();
    assert_eq!(tx.read(right), Ok(38));
    tx.commit().unwrap();
    check(&db, [11, 20, 31, 38, 50]);

    let mut tx = db.begin(&mut cx).unwrap();
    tx.write(left, 32).unwrap();
    tx.write(right, 37).unwrap();
    tx.write(root, 12).unwrap();
    assert_eq!(tx.write(4, 51), Err(Fault::WriteFull));
    tx.abort();
    check(&db, [11, 20, 31, 38, 50]);

    let mut tx = db.begin(&mut cx).unwrap();
    assert_eq!(tx.read(left), Ok(31));
    tx.write(left, 99).unwrap();
    assert_eq!(tx.read(right), Err(Fault::ReadFull));
    tx.abort();
    check(&db, [11, 20, 31, 38, 50]);
    db.begin_exclusive(&mut cx).unwrap().commit().unwrap();
}

fn addresses<B: SegmentedBackend>() {
    let db = example::<B>();
    let other = example::<B>();
    for foreign in [other.fixed(0).unwrap(), other.segment(0, 0).unwrap()] {
        assert_eq!(db.bind(foreign), Err(BindError::ForeignStore));
    }
    assert_eq!(db.fixed(1), Err(BindError::OutOfBounds));
    for (id, offset) in [(0, 2), (3, 0), (usize::MAX, usize::MAX)] {
        assert_eq!(db.segment(id, offset), Err(BindError::OutOfBounds));
    }
    let last = db.bind(db.segment(1, 1).unwrap()).unwrap();
    let unpublished = db.bind(db.segment(2, 0).unwrap()).unwrap();
    assert_eq!((last, unpublished), (4, 5));
    let mut cx = B::scratch::<0, 1>();
    for slot in [unpublished, 6, 7, usize::MAX] {
        let mut tx = db.begin(&mut cx).unwrap();
        tx.write(last, 99).unwrap();
        assert_eq!(tx.read(slot), Err(Fault::OutOfBounds));
        tx.abort();
        let mut tx = db.begin(&mut cx).unwrap();
        tx.write(last, 99).unwrap();
        assert_eq!(tx.write(slot, 0), Err(Fault::OutOfBounds));
        tx.abort();
        check(&db, [10, 20, 30, 40, 50]);
    }
    let empty = Store::<B, 0, 3>::try_new([], 1, &[]).unwrap();
    let mut tx = empty.begin(&mut cx).unwrap();
    assert_eq!(tx.write(0, 4), Err(Fault::OutOfBounds));
    tx.abort();
}

fn exclusion<B: SegmentedBackend>() {
    let db = example::<B>();
    let mut a = B::scratch::<0, 0>();
    let mut b = B::scratch::<0, 0>();
    let holder = db.begin_exclusive(&mut a).unwrap();
    assert_eq!(db.begin(&mut b).err(), Some(BUSY));
    assert_eq!(db.begin_exclusive(&mut b).err(), Some(BUSY));
    holder.abort();
    let reader = db.begin(&mut b).unwrap();
    assert_eq!(db.begin_exclusive(&mut a).err(), Some(BUSY));
    drop(reader);
    db.begin_exclusive(&mut a).unwrap().commit().unwrap();
}

#[test]
fn fixed_prefix_and_two_segments_share_one_attempt() {
    fn exercise<B: SegmentedBackend>() {
        commit_abort_reuse::<B>();
        addresses::<B>();
        exclusion::<B>();
    }
    exercise::<GlobalLock>();
    exercise::<Tl2>();
    exercise::<Norec>();
    exercise::<Tl2WithCounters>();
    exercise::<NorecWithCounters>();
}

#[test]
fn reject_invalid_shapes_and_unrepresentable_table_allocation() {
    for (width, segments) in [
        (0, &[][..]),
        (1, &[&[1, 2][..]][..]),
        (1, &[&[1][..]; 4][..]),
        (usize::MAX, &[][..]),
        (usize::MAX / 3, &[][..]),
    ] {
        assert_eq!(
            Example::<Tl2>::try_new([1], width, segments).err(),
            Some(InitError::InvalidShape)
        );
    }
    assert_eq!(
        Store::<Tl2, 0, 0>::try_new([], 1, &[]).err(),
        Some(InitError::InvalidShape)
    );
    assert_eq!(
        Store::<Tl2, 0, 1>::try_new([], usize::MAX, &[]).err(),
        Some(InitError::InvalidShape)
    );
    assert_eq!(
        Store::<Tl2, 0, { usize::MAX }>::try_new([], 1, &[]).err(),
        Some(InitError::Allocation)
    );
}

#[test]
fn logical_capacity_checks_the_product_and_fixed_prefix_separately() {
    let width = usize::MAX / 32;
    // Both widths fit a single physical segment. No segment is allocated.
    assert!(std::alloc::Layout::array::<<Tl2 as SegmentedBackend>::Cell>(width + 1).is_ok());
    assert_eq!(
        Store::<Tl2, 0, 32>::try_new([], width + 1, &[]).err(),
        Some(InitError::InvalidShape)
    );
    assert_eq!(
        Store::<Tl2, 32, 32>::try_new([0; 32], width, &[]).err(),
        Some(InitError::InvalidShape)
    );
    let db = Store::<Tl2, 31, 32>::try_new([0; 31], width, &[]).unwrap();
    let last = db.segment(31, width - 1).unwrap();
    assert_eq!(db.bind(last), Ok(usize::MAX - 1));
    assert_eq!(db.segment(31, width), Err(BindError::OutOfBounds));
}

#[test]
fn failed_global_start_drops_only_the_contenders_table_borrow() {
    let db = example::<GlobalLock>();
    let mut a = GlobalLock::scratch::<0, 1>();
    let mut b = GlobalLock::scratch::<0, 1>();
    let mut tx = db.begin(&mut a).unwrap();
    tx.write(1, 99).unwrap();
    assert_eq!(db.begin(&mut b).err(), Some(BUSY));
    assert_eq!(db.begin(&mut b).err(), Some(BUSY));
    tx.abort();
    db.begin_exclusive(&mut b).unwrap().commit().unwrap();
    check(&db, [10, 20, 30, 40, 50]);
}

fn stale_read<B: SegmentedBackend>(failed_cas_count: u64, successful_cas_count: u64) {
    let db = example::<B>();
    let mut a = B::scratch::<1, 3>();
    let mut b = B::scratch::<0, 1>();
    let mut tx = db.begin(&mut a).unwrap();
    assert_eq!(tx.read(3), Ok(40));
    let mut rival = db.begin(&mut b).unwrap();
    rival.write(3, 39).unwrap();
    rival.commit().unwrap();
    for slot in [3, 1, 0] {
        tx.write(slot, 99).unwrap();
    }
    assert_eq!(
        tx.commit(),
        Err(Fault::Conflict(ConflictReason::Validation))
    );
    let counts = B::take_counters(&mut a).unwrap();
    assert_eq!(counts.cas_attempts, Some(failed_cas_count));
    assert_eq!(counts.validations, Some(1));
    check(&db, [10, 20, 30, 39, 50]);
    let mut tx = db.begin(&mut a).unwrap();
    for slot in [3, 1, 0] {
        tx.write(slot, 42).unwrap();
    }
    tx.commit().unwrap();
    assert_eq!(
        B::take_counters(&mut a).unwrap().cas_attempts,
        Some(successful_cas_count)
    );
    check(&db, [42, 42, 30, 42, 50]);
}

#[test]
fn intervening_change_invalidates_a_read_in_the_write_set() {
    stale_read::<Tl2WithCounters>(4, 4);
    stale_read::<NorecWithCounters>(1, 1);
}

#[test]
fn writeback_never_reenters_the_table_and_unlocks_before_releasing_it() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use stm_backends::model::{self, Observer, Step};
    use stm_spi::SegmentGuard;

    static STORES: AtomicUsize = AtomicUsize::new(0);
    static DROPPED_AT: AtomicUsize = AtomicUsize::new(0);
    static REENTERED: AtomicBool = AtomicBool::new(false);

    struct Trace;
    impl Observer for Trace {
        fn step(step: Step) {
            if matches!(step, Step::Store(_)) {
                STORES.fetch_add(1, SeqCst);
            }
        }
    }

    struct Borrow<'a, C>(&'a [C]);
    impl<C> SegmentGuard<C> for Borrow<'_, C> {
        fn cell(&self, offset: usize) -> Option<&C> {
            if STORES.load(SeqCst) != 0 {
                REENTERED.store(true, SeqCst);
            }
            self.0.get(offset)
        }
    }
    impl<C> Drop for Borrow<'_, C> {
        fn drop(&mut self) {
            DROPPED_AT.store(STORES.load(SeqCst), SeqCst);
        }
    }

    fn exercise<B: SegmentedBackend>(expected_stores: usize) {
        STORES.store(0, SeqCst);
        DROPPED_AT.store(0, SeqCst);
        let store = B::init([0]);
        let cells = [B::init_cell(1), B::init_cell(2)];
        let mut cx = B::scratch::<0, 3>();
        let mut tx = B::begin_with_segments(&store, &mut cx, Borrow(&cells)).unwrap();
        tx.write(2, 20).unwrap();
        tx.write(0, 30).unwrap();
        tx.write(1, 10).unwrap();
        tx.commit().unwrap();
        assert_eq!(STORES.load(SeqCst), expected_stores);
        assert_eq!(DROPPED_AT.load(SeqCst), expected_stores);
        assert!(!REENTERED.load(SeqCst));
        assert_eq!(B::into_values(store), [30]);
        assert_eq!(cells.map(B::into_value), [10, 20]);
    }
    exercise::<model::Global<Trace>>(4);
    exercise::<model::Tl2<Trace>>(6);
    exercise::<model::Norec<Trace>>(4);
}
