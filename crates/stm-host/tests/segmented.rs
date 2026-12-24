#![forbid(unsafe_code)]

use stm_backends::{
    Dcotl, DcotlWithCounters, Dctl, DctlWithCounters, GlobalLock, Multiverse,
    MultiverseWithCounters, Norec, NorecWithCounters, Tl2, Tl2WithCounters, TwoPlsf,
    TwoPlsfWithCounters,
};
use stm_host::{
    InitError,
    spi::{BindError, Store},
};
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
    // A separate DCTL observer can see a different writer at the same tick.
    // Its first read conflict advances the clock for one fresh observation.
    'observe: for first in [true, false] {
        let mut tx = db.begin_exclusive(&mut cx).unwrap();
        for (slot, value) in expected.into_iter().enumerate() {
            let observed = tx.read(slot);
            if first
                && (B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-"))
                && observed == Err(Fault::Conflict(ConflictReason::Read))
            {
                tx.abort();
                continue 'observe;
            }
            assert_eq!(observed, Ok(value));
        }
        tx.commit().unwrap();
        break;
    }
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
    exercise::<Dctl>();
    exercise::<DctlWithCounters>();
    exercise::<Dcotl>();
    exercise::<DcotlWithCounters>();
    exercise::<TwoPlsf>();
    exercise::<TwoPlsfWithCounters>();
    exercise::<Multiverse>();
    exercise::<MultiverseWithCounters>();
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
    // Leave headroom below isize::MAX for a segment of 16-byte TL2 cells.
    // The logical capacity still reaches usize::MAX without allocating segments.
    const SEGMENTS: usize = 64;
    const PREFIX: usize = SEGMENTS - 1;
    let width = usize::MAX / SEGMENTS;
    assert!(std::alloc::Layout::array::<<Tl2 as SegmentedBackend>::Cell>(width + 1).is_ok());
    assert_eq!(
        Store::<Tl2, 0, SEGMENTS>::try_new([], width + 1, &[]).err(),
        Some(InitError::InvalidShape)
    );
    assert_eq!(
        Store::<Tl2, SEGMENTS, SEGMENTS>::try_new([0; SEGMENTS], width, &[]).err(),
        Some(InitError::InvalidShape)
    );
    let db = Store::<Tl2, PREFIX, SEGMENTS>::try_new([0; PREFIX], width, &[]).unwrap();
    let last = db.segment(SEGMENTS - 1, width - 1).unwrap();
    assert_eq!(db.bind(last), Ok(usize::MAX - 1));
    assert_eq!(db.segment(SEGMENTS - 1, width), Err(BindError::OutOfBounds));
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

fn stale_read<B: SegmentedBackend>(
    reason: ConflictReason,
    failed_cas_count: u64,
    validations: u64,
    successful_cas_count: u64,
) {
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
    assert_eq!(tx.commit(), Err(Fault::Conflict(reason)));
    let counts = B::take_counters(&mut a).unwrap();
    assert_eq!(counts.cas_attempts, Some(failed_cas_count));
    assert_eq!(counts.validations, Some(validations));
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
    use ConflictReason::{Validation, WriteLock};
    stale_read::<Tl2WithCounters>(Validation, 4, 1, 4);
    stale_read::<NorecWithCounters>(Validation, 1, 1, 1);
    stale_read::<DctlWithCounters>(WriteLock, 4, 0, 3);
    stale_read::<DcotlWithCounters>(Validation, 4, 1, 3);
    // After losing the sequence CAS the same scratch registers on restart.
    stale_read::<MultiverseWithCounters>(WriteLock, 1, 1, 2);
}

#[test]
fn writeback_never_reenters_the_table_and_unlocks_before_releasing_it() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use stm_backends::model::{self, Observer, Step};
    use stm_spi::SegmentGuard;

    static STORES: AtomicUsize = AtomicUsize::new(0);
    static CLEARS: AtomicUsize = AtomicUsize::new(0);
    static DROPPED_AT: AtomicUsize = AtomicUsize::new(0);
    static REENTERED: AtomicBool = AtomicBool::new(false);

    struct Trace;
    impl Observer for Trace {
        fn step(step: Step) {
            if matches!(step, Step::Store(_) | Step::Store64(_)) {
                STORES.fetch_add(1, SeqCst);
            }
            if matches!(step, Step::FetchAnd(_)) {
                CLEARS.fetch_add(1, SeqCst);
            }
        }
    }

    struct Borrow<'a, C>(&'a [C]);
    impl<C> SegmentGuard<C> for Borrow<'_, C> {
        type Cell<'a>
            = &'a C
        where
            Self: 'a,
            C: 'a;
        fn cell(&self, offset: usize) -> Option<&C> {
            if STORES.load(SeqCst) != 0 {
                REENTERED.store(true, SeqCst);
            }
            self.0.get(offset)
        }
    }
    impl<C> Drop for Borrow<'_, C> {
        fn drop(&mut self) {
            DROPPED_AT.store(STORES.load(SeqCst) + CLEARS.load(SeqCst), SeqCst);
        }
    }

    fn reset() {
        CLEARS.store(0, SeqCst);
        REENTERED.store(false, SeqCst);
        STORES.store(0, SeqCst);
        DROPPED_AT.store(0, SeqCst);
    }

    fn exercise<B: SegmentedBackend>(expected_stores: usize, expected_clears: usize) {
        reset();
        let store = B::init([0]);
        let cells = [1, 2, 3].map(B::init_cell);
        let mut cx = B::scratch::<2, 3>();
        let mut tx = B::begin_with_segments(&store, &mut cx, Borrow(&cells)).unwrap();
        // Both a read-only slot and an upgraded slot need reader cleanup.
        assert_eq!(tx.read(3), Ok(3));
        assert_eq!(tx.read(1), Ok(1));
        tx.write(2, 20).unwrap();
        tx.write(0, 30).unwrap();
        tx.write(1, 10).unwrap();
        tx.commit().unwrap();
        assert_eq!(STORES.load(SeqCst), expected_stores);
        assert_eq!(CLEARS.load(SeqCst), expected_clears);
        assert_eq!(DROPPED_AT.load(SeqCst), expected_stores + expected_clears);
        assert!(!REENTERED.load(SeqCst));
        assert_eq!(B::into_values(store), [30]);
        assert_eq!(cells.map(B::into_value), [10, 20, 3]);
    }
    exercise::<model::Global<Trace>>(4, 0);
    exercise::<model::Tl2<Trace>>(6, 0);
    exercise::<model::Norec<Trace>>(4, 0);
    exercise::<model::Dctl<Trace>>(9, 0);
    exercise::<model::Dcotl<Trace>>(9, 0);
    // Clear two reader bits and the participant bit before dropping the guard.
    exercise::<model::TwoPlsf<Trace>>(6, 3);
    exercise::<model::Multiverse<Trace>>(7, 0);

    // A registered reader forces the first writeback to target history.
    // Hold it across a second update and check the whole old snapshot.
    type Mv = model::Multiverse<Trace>;
    let store = Mv::init([0]);
    let cells = [1, 2].map(Mv::init_cell);
    let mut reader = Mv::scratch::<3, 0>();
    let mut writer = Mv::scratch::<0, 3>();
    let mut stale = Mv::begin_with_segments(&store, &mut reader, Borrow(&cells)).unwrap();
    let mut first = Mv::begin_with_segments(&store, &mut writer, Borrow(&cells)).unwrap();
    first.write(0, 3).unwrap();
    first.commit().unwrap();
    assert_eq!(stale.read(0), Err(Fault::Conflict(ConflictReason::Read)));
    stale.abort();
    let mut registered = Mv::begin_with_segments(&store, &mut reader, Borrow(&cells)).unwrap();
    reset();
    let mut second = Mv::begin_with_segments(&store, &mut writer, Borrow(&cells)).unwrap();
    for (slot, value) in [30, 10, 20].into_iter().enumerate() {
        second.write(slot, value).unwrap();
    }
    second.commit().unwrap();
    // Three history words, value and version per destination, then sequence.
    assert_eq!(STORES.load(SeqCst), 16);
    assert_eq!(DROPPED_AT.load(SeqCst), 16);
    assert!(!REENTERED.load(SeqCst));
    reset();
    for (slot, value) in [3, 1, 2].into_iter().enumerate() {
        assert_eq!(registered.read(slot), Ok(value));
    }
    registered.commit().unwrap();
    assert_eq!(DROPPED_AT.load(SeqCst), 1);
    assert_eq!(Mv::into_values(store), [30]);
    assert_eq!(cells.map(Mv::into_value), [10, 20]);
}

#[test]
fn policy_storage_and_exact_segment_budgets() {
    use stm::{Bitmap, FreeList, HierarchicalBitmap, Indexed, Policy, WorkerFreeList};
    use stm_host::{ManagementBounds, SizedManager, Spare, TrimOutcome, spi::PoolStore};

    // Use the public manager without unit-test probes or an assumed ABI.
    macro_rules! measure {
        ($kind:ty, $n:literal, $width:literal) => {{
            type Db = PoolStore<Tl2, $n, 2, 17, u32, $kind>;
            const NEED: ManagementBounds = Db::growth_bounds().unwrap();
            type Manager = SizedManager<Tl2, { NEED.reads }, { NEED.writes }>;
            let policy = Policy::max_attempts(1)
                .unwrap()
                .with_instruction_budget(NEED.instructions);
            Manager::new(policy).unwrap();
            type Cell = <Tl2 as SegmentedBackend>::Cell;
            let fixed = size_of::<Db>() + 2 * (size_of::<atomic_refcell::AtomicRefCell<Option<Vec<Cell>>>>() + size_of::<std::sync::atomic::AtomicUsize>() + size_of::<Vec<u32>>());
            let per_segment = $width * size_of::<Cell>() + 17 * size_of::<u32>();
            for count in 0..=2 {
                let budget = (fixed + count * per_segment) as u64;
                assert_eq!(Db::budget_for(count), Some(budget));
                assert_eq!(
                    Db::try_new([0; $n], count, budget - 1).err(),
                    Some(InitError::Budget)
                );
                let db = Db::try_new([0; $n], count, budget).unwrap();
                let (_, published) = db.into_values().unwrap();
                assert_eq!(published.count(), count * $width);
            }
            const TRIM: ManagementBounds = Db::trim_bounds(2).unwrap();
            let mut trimmer = Db::trim_manager::<{ TRIM.reads }, { TRIM.writes }>(
                policy.with_instruction_budget(TRIM.instructions),
                2,
            )
            .unwrap();
            let db = Db::try_new([0; $n], 2, Db::budget_for(2).unwrap()).unwrap();
            let amount = $width * size_of::<Cell>();
            assert_eq!(
                db.try_trim(&mut trimmer, Spare::KeepOne).result,
                Ok(TrimOutcome::Removed { id: 1, bytes: amount as u64 })
            );
            let (header, stored) = db.into_values().unwrap();
            assert_eq!(
                header[stm::segmented::header::USED_BYTES] as usize,
                fixed + per_segment + 17 * 4
            );
            assert_eq!(stored.count(), $width);
            println!(
                "{} fixed {fixed}, segment {per_segment}, total {}, manager {}, {NEED:?}, trim {}, {TRIM:?}",
                stringify!($kind),
                fixed + 2 * per_segment,
                size_of::<Manager>(),
                size_of_val(&trimmer)
            );
        }};
    }
    measure!(FreeList, 14, 34);
    measure!(WorkerFreeList<3>, 16, 34);
    measure!(Indexed, 14, 51);
    measure!(Bitmap, 14, 35);
    measure!(HierarchicalBitmap, 14, 36);
}
