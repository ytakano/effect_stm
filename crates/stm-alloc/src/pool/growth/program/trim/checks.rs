//! Tests run on the real table, with probes only at management boundaries.
use super::*;
use crate::pool::growth::tests::Words;
use std::sync::Arc;
use stm::{Bitmap, HierarchicalBitmap, Indexed, WorkerFreeList};
use stm_backends::{
    Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf, model::SegmentFixture,
};
use stm_spi::{Backend, ConflictReason, RebaseError};

fn policy(units: u32) -> Policy {
    Policy::max_attempts(2)
        .unwrap()
        .with_instruction_budget(units)
}

fn shortage(db: &impl PoolOwner, required: u32) -> SegmentedError {
    SegmentedError::PoolExhausted {
        owner: db.owner_id(),
        required,
    }
}

fn values<B: SegmentedBackend>(db: &impl SegmentedStore<Backend = B>, len: usize) -> Vec<u32> {
    let mut scratch = B::scratch::<160, 0>();
    let mut retry = B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-");
    loop {
        let mut tx = match db.begin(&mut scratch) {
            Err(BeginError::Fault(Fault::Conflict(ConflictReason::Read))) if retry => {
                retry = false;
                continue;
            }
            other => other.unwrap(),
        };
        let image = (0..len).map(|i| tx.read(i)).collect::<Result<Vec<_>, _>>();
        if retry && image == Err(Fault::Conflict(ConflictReason::Read)) {
            retry = false;
            tx.abort();
            continue;
        }
        let image = image.unwrap();
        assert_eq!(tx.read(len), Err(Fault::OutOfBounds));
        tx.abort();
        return image;
    }
}

fn edit(db: &impl SegmentedStore<Backend = Tl2>, writes: &[(usize, u32)]) {
    let mut scratch = Tl2::scratch::<1, 8>();
    let mut tx = db.begin(&mut scratch).unwrap();
    for &(slot, value) in writes {
        tx.write(slot, value).unwrap();
    }
    tx.commit().unwrap();
}

type Sample<B, M> = PoolStore<B, 16, 2, 17, Words<2>, M>;

fn boundaries<B: SegmentedBackend, M: SegmentedPolicy>(events: usize) {
    let budget = Sample::<B, M>::budget_for(2).unwrap();
    let db = Sample::<B, M>::try_new([7; 16], 2, budget).unwrap();
    let need = Sample::<B, M>::trim_bounds(2).unwrap();
    let mut cx = Sample::<B, M>::trim_manager::<84, 39>(policy(need.instructions), 2).unwrap();
    let before = values(&db, 16 + 2 * db.store.width);
    let addresses = || {
        db.store
            .table
            .segments
            .iter()
            .filter_map(|d| d.cells.borrow().as_ref().map(Vec::as_ptr))
            .collect::<Vec<_>>()
    };
    let saved = addresses();
    let buffer = cx.nodes.as_ptr();
    for index in 0..events {
        for (fault, count, error) in [
            (Fault::VersionExhausted, 1, Error::VersionExhausted),
            (
                Fault::Conflict(ConflictReason::Validation),
                2,
                Error::RetryLimit {
                    last: ConflictReason::Validation,
                },
            ),
        ] {
            cx.manager.probe.inject = Some((index, fault, count));
            let report = db.try_trim(&mut cx, Spare::None);
            assert_eq!(report.result, Err(GrowthError::Stm(error)));
            assert_eq!(
                (report.attempts, report.conflicts),
                (count as u32, if count == 1 { 0 } else { 2 })
            );
            assert_eq!(cx.manager.probe.event, index + 1);
            assert_eq!(before, values(&db, before.len()));
            assert_eq!(saved, addresses());
            assert_eq!(
                db.storage_info().unwrap(),
                PoolStorage {
                    published: 2,
                    high_water: 2,
                    retiring_bytes: 0
                }
            );
            assert!(
                db.history
                    .try_lock()
                    .unwrap()
                    .iter()
                    .flatten()
                    .all(|&g| g == 0)
            );
        }
    }
    let report = db.try_trim(&mut cx, Spare::KeepOne);
    assert_eq!(
        report.result,
        Ok(TrimOutcome::Removed {
            id: 1,
            bytes: (db.store.width * size_of::<B::Cell>()) as u64
        })
    );
    assert_eq!(cx.manager.probe.event, events);
    assert_eq!(cx.nodes.as_ptr(), buffer);
    assert_eq!(addresses(), saved[..1]);
    let kept = values(&db, 16 + db.store.width);
    let base = db.header_base();
    assert_eq!(kept[base + FREE], 17);
    assert_eq!(kept[base + PUBLISHED], 1);
    assert_eq!(
        u64::from(kept[base + USED_BYTES]),
        Sample::<B, M>::budget_for_state(2, 1, false).unwrap()
    );
}

#[test]
fn failures_at_every_trim_boundary_preserve_the_original_store() {
    fn check<B: SegmentedBackend>() {
        boundaries::<B, FreeList>(90);
        boundaries::<B, WorkerFreeList<3>>(94);
        boundaries::<B, Indexed>(106);
        boundaries::<B, Bitmap>(58);
        boundaries::<B, HierarchicalBitmap>(62);
    }
    check::<GlobalLock>();
    check::<Tl2>();
    check::<Norec>();
    check::<Dctl>();
    check::<Dcotl>();
    check::<TwoPlsf>();
    check::<Multiverse>();
}

type Db = PoolStore<Tl2, 14, 2, 2, Words<2>>;
const CELL_BYTES: u64 = size_of::<<Tl2 as SegmentedBackend>::Cell>() as u64;
const SEGMENT_BYTES: u64 = 6 * CELL_BYTES;

#[test]
fn bounds_reject_short_managers_and_limit_actual_work() {
    const NEED: ManagementBounds = Db::trim_bounds(2).unwrap();
    assert_eq!(
        NEED,
        ManagementBounds {
            reads: 22,
            writes: 7,
            instructions: 202
        }
    );
    assert_eq!(Db::trim_bounds(3), None);
    assert_eq!(
        PoolStore::<Tl2, 14, 1, 134217728, Words<2>>::trim_bounds(1),
        None
    );
    assert_eq!(Db::budget_for_state(0, 1, false), None);
    assert_eq!(Db::budget_for_state(2, 2, true), None);
    assert_eq!(Db::budget_for_state(3, 0, false), None);
    for (actual, expected) in [
        (
            Db::trim_manager::<21, 7>(policy(202), 2).err(),
            Error::ReadFull,
        ),
        (
            Db::trim_manager::<22, 6>(policy(202), 2).err(),
            Error::WriteFull,
        ),
        (
            Db::trim_manager::<22, 7>(policy(201), 2).err(),
            Error::Budget,
        ),
    ] {
        assert_eq!(actual, Some(GrowthError::Stm(expected)));
    }
    let db = Db::try_new([0; 14], 2, u64::MAX).unwrap();
    let before = values(&db, 26);
    let mut limited = Db::trim_manager::<22, 7>(policy(202), 1).unwrap();
    let r = db.try_trim(&mut limited, Spare::None);
    assert_eq!((r.result, r.attempts, r.conflicts), (Err(Capacity), 1, 0));
    let mut other =
        PoolStore::<Tl2, 14, 2, 1, Words<2>>::trim_manager::<22, 7>(policy(202), 2).unwrap();
    let r = db.try_trim(&mut other, Spare::None);
    assert_eq!((r.result, r.attempts, r.conflicts), (Err(Capacity), 0, 0));
    let mut cx =
        Db::trim_manager::<{ NEED.reads }, { NEED.writes }>(policy(NEED.instructions), 2).unwrap();
    // Stop the private program before success at every smaller budget.
    for units in 1..=NEED.instructions {
        let mut state = policy(units).start();
        match db.trim_once(&mut cx, Spare::None, &mut state) {
            Err(Failure::Stm(Fault::Budget)) => assert_eq!(before, values(&db, 26)),
            Ok(TrimOutcome::Removed { id: 1, .. }) => {
                assert_eq!(state.charge(), Err(Fault::Budget));
                assert_eq!(
                    db.try_trim(&mut limited, Spare::None).result,
                    Ok(TrimOutcome::Removed {
                        id: 0,
                        bytes: SEGMENT_BYTES
                    })
                );
                assert_eq!(
                    db.try_trim(&mut limited, Spare::None).result,
                    Ok(TrimOutcome::Empty)
                );
                return;
            }
            _ => panic!("unexpected trim result"),
        }
    }
    panic!("insufficient declared bound")
}

fn trimmer() -> TrimManager<Tl2, 22, 7> {
    Db::trim_manager(policy(202), 2).unwrap()
}

#[test]
fn retiring_blocks_management_but_neither_holds_the_table_nor_hides_retained_cells() {
    let budget = Db::budget_for(2).unwrap();
    let db = Arc::new(Db::try_new([0; 14], 2, budget).unwrap());
    edit(&*db, &[(20, 12), (23, 24)]);
    let mut cx = trimmer();
    let completed = Arc::new(AtomicBool::new(false));
    let done = completed.clone();
    let owner = db.clone();
    cx.before_drop = Some(Box::new(move || {
        assert_eq!(owner.history.try_lock().unwrap()[1], [6, 12]);
        let probe = || {
            let info = owner.storage_info().unwrap();
            assert_eq!(
                info,
                PoolStorage {
                    published: 1,
                    high_water: 2,
                    retiring_bytes: SEGMENT_BYTES
                }
            );
            assert_eq!(owner.try_reclaim(), Err(InProgress));
            let header = values(&*owner, 20);
            assert_eq!(header[RESERVED], 0);
            assert_eq!(u64::from(header[USED_BYTES]) + info.retiring_bytes, budget);
            let mut growth = Manager::new(policy(32)).unwrap();
            let r = owner.reserve(shortage(&*owner, 3), &mut growth);
            assert_eq!(
                (r.result.unwrap_err(), r.attempts, r.conflicts),
                (InProgress, 1, 0)
            );
            let r = owner.try_trim(&mut trimmer(), Spare::None);
            assert_eq!((r.result, r.attempts, r.conflicts), (Err(InProgress), 1, 0));
            edit(&*owner, &[(15, 71)]);
            assert_eq!(values(&*owner, 20)[15], 71);
        };
        probe();
        std::thread::scope(|scope| scope.spawn(probe).join().unwrap());
        done.store(true, SeqCst);
    }));
    assert_eq!(
        db.try_trim(&mut cx, Spare::None).result,
        Ok(TrimOutcome::Removed {
            id: 1,
            bytes: SEGMENT_BYTES
        })
    );
    assert!(completed.load(SeqCst));
    assert_eq!(db.storage_info().unwrap().retiring_bytes, 0);
    let mut growth = Manager::new(policy(32)).unwrap();
    let p = db
        .reserve(shortage(&*db, 3), &mut growth)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut growth)
        .unwrap();
    assert!(p.fresh.is_none());
    assert_eq!(growth.probe.histories, 0);
    p.publish(&mut growth).result.unwrap();
    let image = values(&*db, 26);
    assert_eq!(image[15], 71);
    assert_eq!(&image[20..], &[12, 0, 4, 24, 0, 1]);
}

#[test]
fn restores_the_partial_last_chunk_of_an_existing_history() {
    type Large = PoolStore<Tl2, 14, 1, 33, Words<2>>;
    let db = Large::try_new([0; 14], 1, Large::budget_for(1).unwrap()).unwrap();
    edit(&db, &[(14, 2), (107, 44), (110, 66)]);
    let before = values(&db, 113);
    let mut cx = Large::trim_manager::<80, 38>(policy(2048), 1).unwrap();
    let mut growth = Manager::new(policy(32)).unwrap();
    for epoch in 1..=2 {
        assert!(matches!(
            db.try_trim(&mut cx, Spare::None).result,
            Ok(TrimOutcome::Removed { id: 0, .. })
        ));
        let right = db
            .reserve(shortage(&db, 1), &mut growth)
            .result
            .unwrap()
            .unwrap();
        let p = right.prepare(&mut growth).unwrap();
        assert!(p.fresh.is_none());
        p.publish(&mut growth).result.unwrap();
        let mut expected = before.clone();
        expected[EPOCH] = epoch;
        expected[TABLE_GENERATION] = 2 * epoch;
        assert_eq!(values(&db, 113), expected);
    }
    assert_eq!((growth.probe.allocations, growth.probe.histories), (2, 0));
}

#[test]
fn history_allocation_failure_keeps_the_right_and_only_cancellation_can_resume() {
    let mut db = Db::try_new([0; 14], 1, Db::budget_for(2).unwrap()).unwrap();
    let mut growth = Manager::new(policy(32)).unwrap();
    let key = shortage(&db, 3);
    let r = db.reserve(key, &mut growth).result.unwrap().unwrap();
    assert_eq!(
        db.try_trim(&mut trimmer(), Spare::None).result,
        Err(InProgress)
    );
    let table = db.store.table.issued.try_lock().unwrap();
    growth.probe.deny_history = true;
    let failed = r.prepare(&mut growth).unwrap_err();
    assert_eq!(
        (failed.cause, failed.attempts, failed.conflicts),
        (CancelCause::Allocation, 2, 2)
    );
    assert_eq!((growth.probe.allocations, growth.probe.histories), (1, 1));
    let cancel = failed.result.unwrap_err().pending;
    drop(table);
    assert_eq!(db.storage_info().unwrap().high_water, 1);
    assert!(cancel.park().is_ok());
    assert_eq!(
        db.try_trim(&mut trimmer(), Spare::None).result,
        Err(InProgress)
    );
    db.rebase().unwrap();
    let Some(Resumed::Cancel(c)) = db.resume_growth().unwrap() else {
        panic!()
    };
    c.resume(&mut growth).result.unwrap();
    let p = db
        .reserve(key, &mut growth)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut growth)
        .unwrap();
    let cell = p.cells.as_ptr();
    let history = p.fresh.as_ref().unwrap().as_ptr();
    growth.probe.inject = Some((23, Fault::VersionExhausted, 1));
    let failed = p.publish(&mut growth).result.unwrap_err();
    assert_eq!(failed.error, GrowthError::Stm(Error::VersionExhausted));
    assert_eq!(db.storage_info().unwrap().high_water, 1);
    failed.prepared.park().unwrap();
    db.rebase().unwrap();
    let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert_eq!(p.cells.as_ptr(), cell);
    assert_eq!(p.fresh.as_ref().unwrap().as_ptr(), history);
    p.publish(&mut growth).result.unwrap();
    assert_eq!(db.storage_info().unwrap().high_water, 2);
    assert_eq!(db.history.try_lock().unwrap()[1].as_ptr(), history);
    assert_eq!((growth.probe.allocations, growth.probe.histories), (2, 2));
}

#[test]
fn trim_and_republication_at_the_clock_generation_and_epoch_limits() {
    let mut db = Db::try_new([0; 14], 2, u64::MAX).unwrap();
    let header = Tl2::fixed_image(&db.store.fixed).1.map(|c| c.0);
    db.store.fixed = Tl2::near_limit(header);
    const G: u32 = u32::MAX >> 3;
    edit(&db, &[(20, 2 * G), (23, 2 * (G - 1)), (21, 97)]);
    edit(&db, &[(EPOCH, u32::MAX - 1)]);
    let saved = values(&db, 26);
    let mut cx = trimmer();
    assert_eq!(
        db.try_trim(&mut cx, Spare::None).result,
        Err(GrowthError::Stm(Error::VersionExhausted))
    );
    assert_eq!(values(&db, 26), saved);
    assert_eq!(db.history.try_lock().unwrap()[1], [0, 0]);
    db.rebase().unwrap();
    assert_eq!(
        db.try_trim(&mut cx, Spare::None).result,
        Ok(TrimOutcome::Removed {
            id: 1,
            bytes: SEGMENT_BYTES
        })
    );
    db.rebase().unwrap();
    assert_eq!(db.history.try_lock().unwrap()[1], [G, G - 1]);
    let address = db.history.try_lock().unwrap()[1].as_ptr();
    let header = Tl2::fixed_image(&db.store.fixed).1.map(|c| c.0);
    db.store.fixed = Tl2::near_limit(header);
    let mut growth = Manager::new(policy(32)).unwrap();
    let err = shortage(&db, 3);
    let r = db.reserve(err, &mut growth).result.unwrap().unwrap();
    assert_eq!(r.key.epoch, u32::MAX);
    edit(&db, &[(15, 11)]);
    let p = r.prepare(&mut growth).unwrap();
    let cells = p.cells.as_ptr();
    assert!(p.fresh.is_none());
    let failed = p.publish(&mut growth).result.unwrap_err();
    assert_eq!(failed.error, GrowthError::Stm(Error::VersionExhausted));
    failed.prepared.park().unwrap();
    db.rebase().unwrap();
    let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert!(p.fresh.is_none());
    assert_eq!(p.cells.as_ptr(), cells);
    p.publish(&mut growth).result.unwrap();
    assert_eq!(db.history.try_lock().unwrap()[1].as_ptr(), address);
    assert_eq!(growth.probe.histories, 0);
    assert_eq!(&values(&db, 26)[20..], &[2 * G, 0, 4, 2 * (G - 1), 0, 1]);
    db.try_trim(&mut cx, Spare::None).result.unwrap();
    db.rebase().unwrap();
    assert_eq!(
        db.reserve(err, &mut growth).result.unwrap_err(),
        GrowthError::EpochExhausted
    );
    assert_eq!(db.history.try_lock().unwrap()[1], [G, G - 1]);
}

#[test]
fn invalid_links_occupancy_summaries_and_headers_never_reach_commit() {
    fn corrupt<M: SegmentedPolicy>(edits: &[(usize, u32)]) {
        let db = Sample::<Tl2, M>::try_new([0; 16], 2, 1u64 << 40).unwrap();
        let mut cx = Sample::<Tl2, M>::trim_manager::<84, 39>(policy(4096), 2).unwrap();
        let before = values(&db, 16 + 2 * db.store.width);
        for &(slot, value) in edits {
            assert_ne!(before[slot], value);
            edit(&db, &[(slot, value)]);
            let invalid = values(&db, before.len());
            let metadata = Tl2::fixed_image(&db.store.fixed);
            assert_eq!(
                db.try_trim(&mut cx, Spare::None).result,
                Err(Mismatch),
                "slot {slot}"
            );
            assert_eq!(invalid, values(&db, before.len()));
            assert_eq!(Tl2::fixed_image(&db.store.fixed), metadata);
            assert_eq!(db.storage_info().unwrap().published, 2);
            edit(&db, &[(slot, before[slot])]);
        }
        assert!(matches!(
            db.try_trim(&mut cx, Spare::None).result,
            Ok(TrimOutcome::Removed { .. })
        ));
    }
    // The last link closes a cycle. Also try a stale root into the tail,
    // a state past the generation limit, and high-word accounting errors.
    corrupt::<FreeList>(&[
        (117, 1),
        (2 + ROOT, 64 + 18),
        (16, 1),
        (16, 1 << 27),
        (2 + FREE, 33),
        (2 + PUBLISHED, 1),
        (2 + RESERVED, 3),
        (2 + RESERVED_BYTES, 1),
        (2 + BUDGET + 1, 99),
        (2 + USED_BYTES + 1, 1),
    ]);
    corrupt::<WorkerFreeList<3>>(&[(HEAD, 2), (15, 1), (117, 1)]);
    corrupt::<Indexed>(&[(67, 35), (151, 2), (151, 0)]);
    corrupt::<Bitmap>(&[(67, u32::MAX - 1), (119, 7)]);
    corrupt::<HierarchicalBitmap>(&[(68, 1), (67, u32::MAX - 1), (120, 7)]);
}

#[test]
fn invalid_descendants_do_not_exhaust_the_hierarchical_write_log() {
    // Debug builds can keep several copies of the 8,471-entry read log
    // on the stack while constructing the 64-bit TL2 trim manager.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(check_invalid_descendants)
        .unwrap()
        .join()
        .unwrap();
}

fn check_invalid_descendants() {
    type Tree = PoolStore<Tl2, 14, 8, 1024, Words<2>, HierarchicalBitmap>;
    const NEED: ManagementBounds = Tree::trim_bounds(8).unwrap();
    assert_eq!(
        (NEED.reads, NEED.writes, NEED.instructions),
        (8471, 8, 304634)
    );
    let db = Tree::try_new([0; 14], 8, Tree::budget_for(8).unwrap()).unwrap();
    let mut cx = Tree::trim_manager::<8471, 8>(policy(NEED.instructions), 8).unwrap();
    let buffer = cx.nodes.as_ptr();
    // Make every retained node live but leave all bitmap words untouched.
    // The upper levels still agree with their children until we reach a leaf.
    let set_prefix = |live| {
        let layout = Tree::layout().unwrap();
        for start in (1..=7 * 1024).step_by(8) {
            let writes = std::array::from_fn::<_, 8, _>(|i| {
                (
                    layout.state(14, start + i as u32).unwrap(),
                    if live { 3 } else { 0 },
                )
            });
            edit(&db, &writes);
        }
        edit(&db, &[(FREE, if live { 1024 } else { 8192 })]);
    };
    let snapshot = || {
        let info = db.storage_info().unwrap();
        let table = &db.store.table;
        let history = db.history.try_lock().unwrap();
        let segments = table
            .segments
            .iter()
            .map(|slot| {
                let cells = slot.cells.borrow();
                let v = cells.as_ref().unwrap();
                (
                    v.as_ptr(),
                    v.iter().map(Tl2::cell_image).collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        let saved = history
            .iter()
            .map(|v| (v.as_ptr(), v.clone()))
            .collect::<Vec<_>>();
        (info, Tl2::fixed_image(&db.store.fixed), segments, saved)
    };
    set_prefix(true);
    let before = snapshot();
    let report = db.try_trim(&mut cx, Spare::None);
    assert_eq!(report.result, Err(Mismatch));
    assert_eq!((report.attempts, report.conflicts), (1, 0));
    assert!(snapshot() == before);
    set_prefix(false);
    assert!(matches!(
        db.try_trim(&mut cx, Spare::None).result,
        Ok(TrimOutcome::Removed { id: 7, .. })
    ));
    assert_eq!(cx.nodes.as_ptr(), buffer);
}

#[test]
fn bad_history_or_a_forgotten_borrow_stops_removal_and_maintenance() {
    let mut db = Db::try_new([0; 14], 2, u64::MAX).unwrap();
    let mut cx = trimmer();
    let original = Tl2::fixed_image(&db.store.fixed);
    db.high_water.store(1, SeqCst);
    assert_eq!(db.try_trim(&mut cx, Spare::None).result, Err(Mismatch));
    assert_eq!(db.rebase(), Err(RebaseError::Mismatch));
    db.high_water.store(2, SeqCst);
    db.retiring.store(true, SeqCst);
    assert_eq!(db.rebase(), Err(RebaseError::Mismatch));
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Mismatch));
    db.retiring.store(false, SeqCst);
    db.history.get_mut().unwrap()[1].pop();
    assert_eq!(db.try_trim(&mut cx, Spare::None).result, Err(Mismatch));
    assert_eq!(db.rebase(), Err(RebaseError::Mismatch));
    db.history.get_mut().unwrap()[1].push(1);
    assert_eq!(db.try_trim(&mut cx, Spare::None).result, Err(Mismatch));
    assert_eq!(Tl2::fixed_image(&db.store.fixed), original);
    db.history.get_mut().unwrap()[1][1] = 0;
    db.try_trim(&mut cx, Spare::None).result.unwrap();
    let mut growth = Manager::new(policy(32)).unwrap();
    let err = shortage(&db, 3);
    db.history.get_mut().unwrap()[1][1] = 1 << 29;
    let r = db.reserve(err, &mut growth).result.unwrap().unwrap();
    let report = r.prepare(&mut growth).unwrap_err();
    assert_eq!(report.cause, CancelCause::Initialization(Mismatch));
    report.result.unwrap();
    db.history.get_mut().unwrap()[1][1] = 0;
    let p = db
        .reserve(err, &mut growth)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut growth)
        .unwrap();
    assert!(p.fresh.is_none());
    p.park().unwrap();
    db.rebase().unwrap();
    let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
        panic!()
    };
    p.cancel(&mut growth).result.unwrap();
    assert_eq!(db.storage_info().unwrap().high_water, 2);
    let mut scratch = Tl2::scratch::<1, 0>();
    std::mem::forget(db.begin(&mut scratch).unwrap());
    let r = db.try_trim(&mut cx, Spare::None);
    assert_eq!(
        r.result,
        Ok(TrimOutcome::Retired {
            id: 0,
            bytes: SEGMENT_BYTES
        })
    );
    assert_eq!((r.attempts, r.conflicts), (1, 0));
    assert_eq!(db.try_reclaim(), Err(InProgress));
    assert_eq!(db.rebase(), Err(RebaseError::Locked));
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Locked));
}

#[test]
#[cfg(target_pointer_width = "64")]
fn large_budget_math_keeps_both_words_without_allocating_the_store() {
    type Wide = PoolStore<Tl2, 14, 500_000, 4096, Words<2>>;
    let high = 490_000;
    let k = 480_000;
    let amount = Wide::budget_for_state(high, k, true).unwrap();
    assert!(amount > u32::MAX as u64);
    assert_eq!(
        amount,
        Wide::budget_for(0).unwrap()
            + high as u64 * 4096 * 4
            + (k as u64 + 1) * 4096 * 3 * CELL_BYTES
    );
    assert_eq!(Wide::budget_for_state(k, k, true), Wide::budget_for(k + 1));
}

#[test]
fn generation_mismatch_closes_both_commit_to_switch_windows() {
    use std::sync::mpsc;
    use std::time::Duration;

    fn run<B: SegmentedBackend>() {
        type Owner<B> = PoolStore<B, WORDS, 2, 2, Words<2>>;
        let db = Owner::<B>::try_new([0; WORDS], 1, u64::MAX).unwrap();
        let mut growth = Manager::new(policy(32)).unwrap();
        let prepared = db
            .reserve(shortage(&db, 3), &mut growth)
            .result
            .unwrap()
            .unwrap()
            .prepare(&mut growth)
            .unwrap();
        let mut prepared = Some(prepared);
        let mut trim = Owner::<B>::trim_manager::<22, 7>(policy(202), 2).unwrap();
        let mut scratch = B::scratch::<2, 0>();
        for publish in [true, false] {
            let (paused, ready) = mpsc::channel();
            let (resume, released) = mpsc::channel();
            let probe = if publish {
                &mut growth.probe
            } else {
                &mut trim.manager.probe
            };
            probe.before_switch = Some((paused, released));
            let expected = if publish { 1 } else { 2 };
            std::thread::scope(|scope| {
                let child = scope.spawn(|| {
                    if publish {
                        prepared
                            .take()
                            .unwrap()
                            .publish(&mut growth)
                            .result
                            .unwrap();
                    } else {
                        assert_eq!(
                            db.try_trim(&mut trim, Spare::None).result,
                            Ok(TrimOutcome::Removed {
                                id: 1,
                                bytes: (6 * size_of::<B::Cell>()) as u64,
                            })
                        );
                    }
                });
                ready.recv_timeout(Duration::from_secs(5)).unwrap();
                assert_eq!(db.store.table.current().published(), expected);
                // The first encounter with a different writer at the same
                // tick advances the clock before a successful STM read.
                if B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-") {
                    assert_eq!(
                        db.begin(&mut scratch).err(),
                        Some(BeginError::Fault(Fault::Conflict(ConflictReason::Read)))
                    );
                }
                for _ in 0..2 {
                    assert_eq!(db.begin(&mut scratch).err(), Some(crate::BUSY));
                }
                resume.send(()).unwrap();
                child.join().unwrap();
            });
            let mut tx = db.begin(&mut scratch).unwrap();
            assert_eq!(tx.read(PUBLISHED), Ok(3 - expected as u32));
            tx.commit().unwrap();
        }
    }
    run::<GlobalLock>();
    run::<Dctl>();
    run::<Dcotl>();
    run::<Tl2>();
    run::<Norec>();
    run::<TwoPlsf>();
    run::<Multiverse>();
}

#[test]
fn failed_trim_candidate_is_skipped_and_the_final_generation_survives_maintenance() {
    let mut db = Db::try_new([0; WORDS], 2, Db::budget_for(2).unwrap()).unwrap();
    *db.store.table.issued.get_mut().unwrap() = u32::MAX - 2;
    let mut trim = Db::trim_manager::<22, 7>(Policy::max_attempts(1).unwrap(), 2).unwrap();
    // The next generation is already consumed if final validation fails.
    let before = values(&db, 26);
    trim.manager.probe.inject = Some((29, Fault::VersionExhausted, 1));
    assert_eq!(
        db.try_trim(&mut trim, Spare::None).result,
        Err(GrowthError::Stm(Error::VersionExhausted))
    );
    assert_eq!(values(&db, 26), before);
    assert_eq!(*db.store.table.issued.get_mut().unwrap(), u32::MAX - 1);
    assert!(matches!(
        db.try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Removed { .. })
    ));
    let final_state = values(&db, 20);
    assert_eq!(final_state[TABLE_GENERATION], u32::MAX);
    assert_eq!(final_state[EPOCH], before[EPOCH]);
    db.rebase().unwrap();
    assert_eq!(values(&db, 20), final_state);
    assert_eq!(
        db.try_trim(&mut trim, Spare::None).result,
        Err(GrowthError::TableGenerationExhausted)
    );
    let mut growth = Manager::<Tl2>::new(policy(32)).unwrap();
    let prepared = db
        .reserve(shortage(&db, 3), &mut growth)
        .result
        .unwrap()
        .unwrap()
        .prepare(&mut growth)
        .unwrap();
    let failed = prepared.publish(&mut growth).result.unwrap_err();
    assert_eq!(failed.error, GrowthError::TableGenerationExhausted);
    failed.prepared.cancel(&mut growth).result.unwrap();
    assert_eq!(values(&db, 20)[TABLE_GENERATION], u32::MAX);
}
