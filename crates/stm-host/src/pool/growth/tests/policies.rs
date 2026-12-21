//! Policy-specific publication, linear rights and maintenance boundaries.
use super::*;
use stm::{Bitmap, HierarchicalBitmap, Indexed, WorkerFreeList};
use stm_backends::model::SegmentFixture;
use stm_spi::{Backend, RebaseError};

fn exhausted(db: &impl PoolOwner, required: u32) -> SegmentedError {
    SegmentedError::PoolExhausted {
        owner: db.owner_id(),
        required,
    }
}

fn policy(units: u32) -> Policy {
    Policy::max_attempts(2)
        .unwrap()
        .with_instruction_budget(units)
}

fn change(db: &impl SegmentedStore<Backend = Tl2>, writes: &[(usize, u32)]) {
    let mut scratch = Tl2::scratch::<1, 48>();
    let mut tx = db.begin(&mut scratch).unwrap();
    for &(slot, value) in writes {
        tx.write(slot, value).unwrap();
    }
    tx.commit().unwrap();
}

#[test]
fn scalar_list_growth_and_trim_reuse_the_only_payload_word() {
    type Lists<M> = PoolStore<Tl2, 17, 2, 2, u32, M>;
    fn check<M: SegmentedPolicy>(initial: [u32; 4], added: [u32; 4]) {
        let db = Lists::<M>::try_new([77; 17], 1, Lists::<M>::budget_for(2).unwrap()).unwrap();
        let base = db.header_base();
        assert!(db.arena::<1>(base - 2).is_ok());
        assert!(db.arena::<1>(base - 1).is_err());
        let mut manager = SizedManager::<Tl2, 14, 14>::new(policy(52)).unwrap();
        let mut trim = Lists::<M>::trim_manager::<23, 7>(policy(210), 2).unwrap();
        let verify = |words: &[u32]| {
            let mut scratch = Tl2::scratch::<9, 0>();
            let mut tx = db.begin(&mut scratch).unwrap();
            for (i, &word) in words.iter().enumerate() {
                assert_eq!(tx.read(17 + i), Ok(word));
            }
            assert_eq!(tx.read(17 + words.len()), Err(Fault::OutOfBounds));
            tx.abort();
        };
        verify(&initial);
        for _ in 0..2 {
            db.reserve(exhausted(&db, 3), &mut manager)
                .result
                .unwrap()
                .unwrap()
                .prepare(&mut manager)
                .unwrap()
                .publish(&mut manager)
                .result
                .unwrap();
            verify(&[initial, added].concat());
            assert!(matches!(
                db.try_trim(&mut trim, Spare::KeepOne).result,
                Ok(TrimOutcome::Removed { id: 1, .. })
            ));
            verify(&initial);
        }
    }
    check::<FreeList>([0, 2, 0, 0], [0, 4, 0, 1]);
    check::<WorkerFreeList<2>>([0; 4], [0, 1, 0, 2]);
}

#[test]
fn reject_unrepresentable_shapes_and_costs_before_allocation() {
    struct Huge;
    impl NodeCells for Huge {
        const CELLS: usize = usize::MAX / 2;
    }
    type MissingHead = PoolStore<Tl2, 14, 2, 2, Words<2>, WorkerFreeList<3>>;
    type Long = PoolStore<Tl2, 14, 1, 536870912, Words<2>, Indexed>;
    assert_eq!(MissingHead::growth_bounds(), None);
    assert_eq!(
        MissingHead::try_new([0; 14], 0, u64::MAX).err(),
        Some(InitError::InvalidShape)
    );
    assert_eq!(
        PoolStore::<Tl2, 14, 2, 2, Words<2>, WorkerFreeList<0>>::budget_for(0),
        None
    );
    assert_eq!(
        PoolStore::<Tl2, 18, 2, 2, Words<2>, WorkerFreeList<5>>::growth_bounds(),
        None
    );
    assert_eq!(PoolStore::<Tl2, 14, 1, 1, Huge>::budget_for(0), None);
    assert_eq!(Long::growth_bounds(), None);
    assert_eq!(Long::budget_for(0), None);
    assert_eq!(
        Long::try_new([0; 14], 0, u64::MAX).err(),
        Some(InitError::InvalidShape)
    );
    #[cfg(target_pointer_width = "64")]
    {
        type Deep = PoolStore<Tl2, 14, 1, 1073741825, Words<2>, HierarchicalBitmap>;
        let words: usize = (0..7)
            .map(|i| 1073741825usize.div_ceil(32 << (5 * i)))
            .sum();
        let need = Deep::growth_bounds().unwrap();
        assert_eq!(need.reads, 12 + words + 7);
        assert_eq!(need.writes, 10 + 2 * (words + 7));
        assert_eq!(
            Deep::budget_for(1).unwrap() - Deep::budget_for(0).unwrap(),
            ((1073741825 * 3 + words) * size_of::<<Tl2 as SegmentedBackend>::Cell>()
                + 1073741825 * size_of::<u32>()) as u64
        );
    }
}

#[test]
fn changing_managers_checks_each_request_before_staging() {
    type Stack = PoolStore<Tl2, 14, 2, 3, Words<2>, Indexed>;
    const NEED: ManagementBounds = Stack::growth_bounds().unwrap();
    type Exact = SizedManager<Tl2, { NEED.reads }, { NEED.writes }>;
    let mut ok = Exact::new(policy(NEED.instructions)).unwrap();
    let mut short = Exact::new(policy(NEED.instructions - 1)).unwrap();
    let mut small_r =
        SizedManager::<Tl2, { NEED.reads - 1 }, { NEED.writes }>::new(policy(NEED.instructions))
            .unwrap();
    let mut small_w =
        SizedManager::<Tl2, { NEED.reads }, { NEED.writes - 1 }>::new(policy(NEED.instructions))
            .unwrap();
    let budget = Stack::budget_for(2).unwrap();
    assert_eq!(Stack::budget_for(3), None);
    assert_eq!(
        Stack::try_new([0; 14], 2, budget - 1).err(),
        Some(InitError::Budget)
    );
    Stack::try_new([0; 14], 2, budget).unwrap();
    let low = Stack::try_new([0; 14], 1, budget - 1).unwrap();
    assert_eq!(
        low.reserve(exhausted(&low, 4), &mut ok).result.unwrap_err(),
        ByteBudget
    );
    let mut db = Stack::try_new([0; 14], 1, budget).unwrap();
    let err = exhausted(&db, 4);
    let image = || Tl2::fixed_image(&db.store.fixed);
    let initial = image();
    for (report, expected) in [
        (db.reserve(err, &mut short), Error::Budget),
        (db.reserve(err, &mut small_r), Error::ReadFull),
        (db.reserve(err, &mut small_w), Error::WriteFull),
    ] {
        assert_eq!(
            (
                report.attempts,
                report.conflicts,
                report.result.unwrap_err()
            ),
            (0, 0, Stm(expected))
        );
    }
    assert_eq!(image(), initial);
    let p = db
        .reserve(err, &mut ok)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut ok)
        .unwrap();
    let staged = prepared_image::<Tl2>(&p.cells);
    let ptr = p.cells.as_ptr();
    let key = p.reserved.key;
    let reserved = image();
    let table = db.store.table.issued.try_lock().unwrap();
    let mut p = p;
    for expected in [Error::Budget, Error::ReadFull, Error::WriteFull] {
        let report = match expected {
            Error::Budget => p.publish(&mut short),
            Error::ReadFull => p.publish(&mut small_r),
            _ => p.publish(&mut small_w),
        };
        let failure = report.result.unwrap_err();
        assert_eq!(
            (report.attempts, report.conflicts, failure.error),
            (0, 0, Stm(expected))
        );
        p = failure.prepared;
        assert_eq!((p.cells.as_ptr(), p.reserved.key), (ptr, key));
        assert_eq!(prepared_image::<Tl2>(&p.cells), staged);
        assert_eq!(image(), reserved);
    }
    drop(table);
    let mut missing = SizedManager::<Tl2, 4, 3>::new(policy(32)).unwrap();
    let mut narrow = SizedManager::<Tl2, 5, 2>::new(policy(32)).unwrap();
    let mut cancel = SizedManager::<Tl2, 5, 3>::new(policy(32)).unwrap();
    let report = p.cancel(&mut missing);
    let failure = report.result.unwrap_err();
    assert_eq!(
        report.cause,
        CancelCause::Publication(Stm(Error::WriteFull))
    );
    assert_eq!((report.attempts, failure.error), (0, Stm(Error::ReadFull)));
    let report = failure.pending.resume(&mut narrow);
    let failure = report.result.unwrap_err();
    assert_eq!((report.attempts, failure.error), (0, Stm(Error::WriteFull)));
    assert_eq!(image(), reserved);
    assert!(failure.pending.park().is_ok());
    db.rebase().unwrap();
    let Some(Resumed::Cancel(c)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert_eq!(c.reserved.key, key);
    let report = c.resume(&mut cancel);
    assert_eq!(
        report.cause,
        CancelCause::Publication(Stm(Error::WriteFull))
    );
    report.result.unwrap();
    let r = db.reserve(err, &mut ok).result.unwrap().unwrap();
    assert_eq!((r.key.id, r.key.epoch), (key.id, key.epoch + 1));
    ok.probe.deny_allocation = true;
    let report = r.prepare(&mut ok).unwrap_err();
    assert_eq!(report.cause, CancelCause::Allocation);
    report.result.unwrap();
    db.reserve(err, &mut ok)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut ok)
        .unwrap()
        .publish(&mut ok)
        .result
        .unwrap();
    let (header, _) = db.into_values().unwrap();
    assert_eq!(amount(&header, USED_BYTES), budget);
    assert_eq!(amount(&header, RESERVED_BYTES), 0);
}

type Sample<B, M> = PoolStore<B, 16, 2, 17, Words<2>, M>;

fn snapshot<B: SegmentedBackend, M: SegmentedPolicy>(db: &Sample<B, M>) -> Vec<u32> {
    let len = 16 + db.store.width * db.store.table.current().published();
    let mut scratch = B::scratch::<160, 0>();
    // Only the DCTL family can see the last writer at the same tick
    // during a quiescent observation. Its read conflict advances the clock.
    let mut may_retry = matches!(
        B::ID,
        Dctl::ID
            | Dcotl::ID
            | stm_backends::DctlWithCounters::ID
            | stm_backends::DcotlWithCounters::ID
    );
    loop {
        let mut tx = match db.begin(&mut scratch) {
            Err(BeginError::Fault(Fault::Conflict(ConflictReason::Read))) if may_retry => {
                may_retry = false;
                continue;
            }
            other => other.unwrap(),
        };
        let image = (0..len).map(|i| tx.read(i)).collect::<Result<Vec<_>, _>>();
        if may_retry && image == Err(Fault::Conflict(ConflictReason::Read)) {
            may_retry = false;
            tx.abort();
            continue;
        }
        assert_eq!(tx.read(len), Err(Fault::OutOfBounds));
        tx.abort();
        return image.unwrap();
    }
}

type PreparedImage = Vec<(u32, u64)>;

fn prepared_image<B: SegmentFixture>(cells: &[B::Cell]) -> PreparedImage {
    // The fixture exposes only part of the metadata. Check all initial
    // metadata via the backend before taking its per-cell projection.
    B::check_segment(cells, true).unwrap();
    cells.iter().map(B::cell_image).collect()
}

fn publish_faults<B: SegmentedBackend, M: SegmentedPolicy>(
    events: usize,
    units: u32,
    inspect: fn(&[B::Cell]) -> PreparedImage,
    expected_words: &[u32],
) {
    let limits = Sample::<B, M>::growth_bounds().unwrap();
    let budget = Sample::<B, M>::budget_for(2).unwrap();
    let db = Sample::<B, M>::try_new([97; 16], 1, budget).unwrap();
    let mut cx = SizedManager::<B, 29, 44>::new(policy(limits.instructions)).unwrap();
    let mut p = db
        .reserve(exhausted(&db, 18), &mut cx)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut cx)
        .unwrap();
    let staged = inspect(&p.cells);
    let history = p.fresh.as_ref().unwrap().as_ptr();
    let check_history = |fresh: &Option<Vec<u32>>| {
        assert_eq!(fresh.as_ref().unwrap().as_ptr(), history);
        assert_eq!(fresh.as_deref(), Some([0; 17].as_slice()));
        assert_eq!(db.storage_info().unwrap().high_water, 1);
    };
    check_history(&p.fresh);
    assert_eq!(
        staged.iter().map(|cell| cell.0).collect::<Vec<_>>(),
        expected_words
    );
    let saved = snapshot(&db);
    let ptr = p.cells.as_ptr();
    let key = p.reserved.key;
    for index in 0..events {
        for (fault, count, expected) in [
            (Fault::VersionExhausted, 1, Stm(Error::VersionExhausted)),
            (
                Fault::Conflict(ConflictReason::Validation),
                2,
                Stm(Error::RetryLimit {
                    last: ConflictReason::Validation,
                }),
            ),
        ] {
            cx.probe.inject = Some((index, fault, count));
            let r = p.publish(&mut cx);
            let e = r.result.unwrap_err();
            assert_eq!(
                (e.error, r.attempts, r.conflicts),
                (expected, count as u32, if count == 1 { 0 } else { 2 })
            );
            p = e.prepared;
            check_history(&p.fresh);
            assert_eq!((p.cells.as_ptr(), p.reserved.key), (ptr, key));
            assert_eq!(inspect(&p.cells), staged);
            assert_eq!(snapshot(&db), saved);
        }
    }
    // Exercise the actual path length independently of the conservative
    // preflight. One less instruction must abort before the commit.
    let mut state = policy(units - 1).start();
    assert!(matches!(
        db.once(Operation::Publish(key), &mut cx, &mut state, Some(&mut p)),
        Err(Failure::Stm(Fault::Budget))
    ));
    assert_eq!(snapshot(&db), saved);
    assert_eq!((p.cells.as_ptr(), p.reserved.key), (ptr, key));
    assert_eq!(inspect(&p.cells), staged);
    check_history(&p.fresh);
    let mut state = policy(units).start();
    assert!(
        db.once(Operation::Publish(key), &mut cx, &mut state, Some(&mut p))
            .is_ok()
    );
    assert!(p.cells.is_empty());
    assert!(p.fresh.is_none());
    assert_eq!(db.history.try_lock().unwrap()[1].as_ptr(), history);
    assert_eq!(db.storage_info().unwrap().high_water, 2);
    assert_eq!(cx.probe.event, events);
    assert_eq!(cx.probe.allocations, 1);
    assert_eq!(
        db.store.table.segments[1]
            .cells
            .borrow()
            .as_ref()
            .unwrap()
            .as_ptr(),
        ptr
    );
    let image = snapshot(&db);
    let header = &image[db.header_base()..16];
    assert_eq!(header[PUBLISHED], 2);
    assert_eq!(header[FREE], 34);
    assert_eq!(amount(header, USED_BYTES), budget);
    assert_eq!(amount(header, RESERVED_BYTES), 0);
    assert!(image[..db.header_base()].iter().all(|&v| v == 97));
}

#[test]
fn every_additional_publication_boundary_preserves_cells_and_rights() {
    fn check<B: SegmentedBackend>(inspect: fn(&[B::Cell]) -> PreparedImage) {
        // Segment 1 contains nodes 18..=34. On each of three lists,
        // the final link stays zero until the publication commits.
        let mut links = [0; 51];
        for i in 0..14 {
            links[3 * i + 2] = 21 + i as u32;
        }
        publish_faults::<B, WorkerFreeList<3>>(30, 46, inspect, &links);
        publish_faults::<B, Indexed>(56, 100, inspect, &[0; 68]);
        publish_faults::<B, Bitmap>(26, 41, inspect, &[0; 52]);
        publish_faults::<B, HierarchicalBitmap>(28, 46, inspect, &[0; 53]);
    }
    check::<GlobalLock>(|cells| {
        cells
            .iter()
            .map(|cell| (cell.load(std::sync::atomic::Ordering::SeqCst), 0))
            .collect()
    });
    check::<Tl2>(prepared_image::<Tl2>);
    check::<Norec>(prepared_image::<Norec>);
    check::<Dctl>(prepared_image::<Dctl>);
    check::<Dcotl>(prepared_image::<Dcotl>);
    check::<TwoPlsf>(prepared_image::<TwoPlsf>);
    check::<Multiverse>(prepared_image::<Multiverse>);
}

#[test]
fn partial_empty_child_restores_parent_across_three_levels() {
    type Tree = PoolStore<Tl2, 14, 61, 17, Words<2>, HierarchicalBitmap>;
    const M: usize = 51 + 3;
    let mut db = Tree::try_new([0; 14], 60, Tree::budget_for(61).unwrap()).unwrap();
    let mut manager = SizedManager::<Tl2, 18, 22>::new(policy(96)).unwrap();
    // Node 993 starts leaf 31 in segment 58. Its last four bits and
    // parent bit 31 must be set even if the old child becomes empty.
    const LEAF: usize = 14 + 58 * M + 51;
    const PARENT: usize = 14 + 52;
    let p = db
        .reserve(exhausted(&db, 1021), &mut manager)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut manager)
        .unwrap();
    let staged = prepared_image::<Tl2>(&p.cells);
    let ptr = p.cells.as_ptr();
    let mut edits = vec![(FREE, 992), (LEAF, 0), (PARENT, 0x7fff_ffff)];
    for i in 992..1020 {
        edits.push((14 + (i / 17) * M + (i % 17) * 3, 3));
    }
    change(&db, &edits);
    // Bit 28 would refer to the as-yet unpublished node 1021.
    change(&db, &[(LEAF, 1 << 28)]);
    let before = Tl2::fixed_image(&db.store.fixed);
    let failure = p.publish(&mut manager).result.unwrap_err();
    assert_eq!(failure.error, Mismatch);
    assert_eq!(prepared_image::<Tl2>(&failure.prepared.cells), staged);
    assert_eq!(failure.prepared.cells.as_ptr(), ptr);
    assert_eq!(Tl2::fixed_image(&db.store.fixed), before);
    change(&db, &[(LEAF, 0)]);
    failure.prepared.park().unwrap();
    db.rebase().unwrap();
    let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert_eq!(p.cells.as_ptr(), ptr);
    p.publish(&mut manager).result.unwrap();
    db.rebase().unwrap();
    let (header, cells) = db.into_values().unwrap();
    let cells = cells.collect::<Vec<_>>();
    assert_eq!((header[FREE], header[PUBLISHED]), (1009, 61));
    assert_eq!(cells[LEAF - 14], 0xf000_0000);
    assert_eq!(&cells[51..54], &[u32::MAX, u32::MAX, 3]);
    assert_eq!(&cells[59 * M + 51..60 * M], &[0, 0, 0]);
    assert_eq!(&cells[60 * M + 51..], &[0x1fff, 1, 0]);
}

#[test]
fn indexed_attachment_observes_released_entries_and_clears_no_live_payload() {
    type Stack = PoolStore<Tl2, 14, 2, 3, Words<3>, Indexed>;
    let mut db = Stack::try_new([0; 14], 1, u64::MAX).unwrap();
    let mut manager = SizedManager::<Tl2, 15, 16>::new(policy(60)).unwrap();
    const ARRAY: usize = 14 + 12;
    // All three slots were popped. Two nodes are returned during preparation.
    change(
        &db,
        &[
            (FREE, 0),
            (14, 3),
            (18, 3),
            (22, 3),
            (19, 81),
            (ARRAY, 0),
            (ARRAY + 1, 0),
            (ARRAY + 2, 0),
        ],
    );
    let p = db
        .reserve(exhausted(&db, 1), &mut manager)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut manager)
        .unwrap();
    let staged = prepared_image::<Tl2>(&p.cells);
    change(
        &db,
        &[(FREE, 2), (14, 2), (22, 2), (ARRAY, 1), (ARRAY + 1, 3)],
    );
    change(&db, &[(ARRAY + 2, 1)]);
    let failure = p.publish(&mut manager).result.unwrap_err();
    assert_eq!(failure.error, Mismatch);
    assert_eq!(prepared_image::<Tl2>(&failure.prepared.cells), staged);
    change(&db, &[(ARRAY + 2, 0)]);
    failure.prepared.publish(&mut manager).result.unwrap();
    assert!(
        db.reserve(exhausted(&db, 1), &mut manager)
            .result
            .unwrap()
            .is_none()
    );
    change(&db, &[(HEAD, 1)]);
    assert_eq!(db.rebase(), Err(RebaseError::Mismatch));
    change(&db, &[(HEAD, 0)]);
    db.rebase().unwrap();
    let (header, cells) = db.into_values().unwrap();
    let cells = cells.collect::<Vec<_>>();
    assert_eq!(header[FREE], 5);
    assert_eq!(&cells[12..15], &[1, 3, 6]);
    assert_eq!(&cells[27..30], &[5, 4, 0]);
    assert_eq!(&cells[4..8], &[3, 81, 0, 0]);
}

#[test]
fn worker_attachment_handles_partial_rotations_and_nonzero_header_base() {
    type Lists = PoolStore<Tl2, 18, 3, 2, Words<2>, WorkerFreeList<4>>;
    let mut db = Lists::try_new([55; 18], 2, Lists::budget_for(3).unwrap()).unwrap();
    let mut manager = SizedManager::<Tl2, 14, 14>::new(policy(52)).unwrap();
    assert_eq!(db.header_base(), 1);
    assert!(db.tvar(0).is_ok());
    assert!(db.tvar(1).is_err());
    change(&db, &[(1 + HEAD, 0), (1 + FREE, 3), (18, 3)]);
    db.rebase().unwrap();
    // A head on the wrong list prevents maintenance, even when list 0 is empty.
    change(&db, &[(17, 2)]);
    let before = Tl2::fixed_image(&db.store.fixed);
    assert_eq!(db.rebase(), Err(RebaseError::Mismatch));
    assert_eq!(Tl2::fixed_image(&db.store.fixed), before);
    change(&db, &[(17, 4)]);
    let p = db
        .reserve(exhausted(&db, 4), &mut manager)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut manager)
        .unwrap();
    let staged = prepared_image::<Tl2>(&p.cells);
    // List 0 gains node 1. The second affected list has an invalid head.
    change(&db, &[(18, 2), (1 + HEAD, 1), (1 + FREE, 4), (15, 4)]);
    let before = Tl2::fixed_image(&db.store.fixed);
    let failure = p.publish(&mut manager).result.unwrap_err();
    assert_eq!(failure.error, Mismatch);
    assert_eq!(prepared_image::<Tl2>(&failure.prepared.cells), staged);
    assert_eq!(Tl2::fixed_image(&db.store.fixed), before);
    change(&db, &[(15, 2)]);
    failure.prepared.publish(&mut manager).result.unwrap();
    db.rebase().unwrap();
    let (header, cells) = db.into_values().unwrap();
    assert_eq!((header[0], header[1 + HEAD], header[1 + FREE]), (55, 5, 6));
    assert_eq!(&header[15..], &[6, 3, 4]);
    assert_eq!(&cells.collect::<Vec<_>>()[12..], &[0, 0, 1, 0, 0, 2]);
}

#[test]
fn diagnostics_and_staged_metadata_survive_maintenance() {
    fn verify<B: SegmentFixture, M: SegmentedPolicy>() {
        let mut db = Sample::<B, M>::try_new([0; 16], 1, u64::MAX).unwrap();
        let mut cx = SizedManager::<B, 29, 44>::new(policy(256)).unwrap();
        let p = db
            .reserve(exhausted(&db, 18), &mut cx)
            .result
            .unwrap()
            .unwrap()
            .prepare(&mut cx)
            .unwrap();
        let ptr = p.cells.as_ptr();
        let before = snapshot(&db);
        let initial = prepared_image::<B>(&p.cells);
        cx.probe.inject = Some((0, Fault::Conflict(ConflictReason::Begin), 2));
        let r = p.publish(&mut cx);
        assert_eq!((r.attempts, r.conflicts), (2, 2));
        let fail = r.result.unwrap_err();
        assert_eq!(
            fail.error,
            Stm(Error::RetryLimit {
                last: ConflictReason::Begin
            })
        );
        assert_eq!(prepared_image::<B>(&fail.prepared.cells), initial);
        fail.prepared.park().unwrap();
        assert!(cx.take_counters().unwrap().cas_attempts.unwrap() > 0);
        db.rebase().unwrap();
        assert_eq!(before, snapshot(&db));
        let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
            panic!()
        };
        assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(0));
        assert_eq!(p.cells.as_ptr(), ptr);
        assert_eq!(prepared_image::<B>(&p.cells), initial);
        p.publish(&mut cx).result.unwrap();
        assert!(cx.take_counters().unwrap().cas_attempts.unwrap() > 0);
        let published = snapshot(&db);
        db.rebase().unwrap();
        assert_eq!(snapshot(&db), published);
        assert_eq!(
            db.store.table.segments[1]
                .cells
                .borrow()
                .as_ref()
                .unwrap()
                .as_ptr(),
            ptr
        );
        assert!(db.resume_growth().unwrap().is_none());
        assert_eq!(cx.probe.allocations, 1);
        let need = Sample::<B, M>::trim_bounds(2).unwrap();
        let mut trim =
            Sample::<B, M>::trim_manager::<84, 39>(policy(need.instructions), 2).unwrap();
        let guard = db.store.table.issued.try_lock().unwrap();
        let blocked = db.try_trim(&mut trim, Spare::None);
        assert_eq!((blocked.attempts, blocked.conflicts), (2, 2));
        assert_eq!(trim.take_counters().unwrap().cas_attempts, Some(0));
        drop(guard);
        assert!(matches!(
            db.try_trim(&mut trim, Spare::KeepOne).result,
            Ok(TrimOutcome::Removed { id: 1, .. })
        ));
        assert!(trim.take_counters().unwrap().cas_attempts.unwrap() > 0);
        db.rebase().unwrap();
        assert_eq!(trim.take_counters().unwrap().cas_attempts, Some(0));
        assert!(matches!(
            db.try_trim(&mut trim, Spare::None).result,
            Ok(TrimOutcome::Removed { id: 0, .. })
        ));
        assert!(trim.take_counters().unwrap().cas_attempts.unwrap() > 0);
    }
    fn all<B: SegmentFixture>() {
        verify::<B, FreeList>();
        verify::<B, WorkerFreeList<3>>();
        verify::<B, Indexed>();
        verify::<B, Bitmap>();
        verify::<B, HierarchicalBitmap>();
    }
    all::<stm_backends::Tl2WithCounters>();
    all::<stm_backends::NorecWithCounters>();
    all::<stm_backends::DctlWithCounters>();
    all::<stm_backends::DcotlWithCounters>();
    all::<stm_backends::TwoPlsfWithCounters>();
    all::<stm_backends::MultiverseWithCounters>();
}
