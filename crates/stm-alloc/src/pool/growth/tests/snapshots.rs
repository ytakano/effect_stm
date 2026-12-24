//! Deterministic handoffs before backend start and across the commit window.
use super::*;
use stm_spi::{Backend, RebaseError, SegmentGuard};

#[cfg(feature = "pool-diagnostic")]
#[test]
fn manager_timestamps_distinguish_retirement_reclamation_and_immediate_release() {
    use crate::{PoolTimestamps, take_pool_begin_failures, take_pool_timestamps};
    let db = Db::<GlobalLock>::try_new([0; WORDS], 1, budget::<GlobalLock>()).unwrap();
    let mut growth = manager::<GlobalLock>();
    let prepared = reserve(&db, &mut growth).prepare(&mut growth).unwrap();
    assert!(take_pool_timestamps().commit.is_some());
    prepared.publish(&mut growth).result.unwrap();
    let events = take_pool_timestamps();
    assert!(events.commit.unwrap() <= events.switch.unwrap());
    assert_eq!(events.release, None);
    let pin = db.store.table.acquire(false).unwrap();
    let mut trim =
        Db::<GlobalLock>::trim_manager::<22, 7>(Policy::max_attempts(1).unwrap(), 2).unwrap();
    assert!(matches!(
        db.try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Retired { .. })
    ));
    let events = take_pool_timestamps();
    assert!(events.commit.unwrap() <= events.switch.unwrap());
    assert_eq!(events.release, None);
    assert_eq!(db.try_reclaim(), Err(InProgress));
    assert_eq!(take_pool_timestamps(), PoolTimestamps::default());
    drop(pin);
    db.try_reclaim().unwrap().unwrap();
    let events = take_pool_timestamps();
    assert!(events.release.is_some());
    assert_eq!((events.commit, events.switch), (None, None));
    let exclusive = db.store.table.acquire(true).unwrap();
    let mut scratch = GlobalLock::scratch::<1, 0>();
    take_pool_begin_failures();
    assert_eq!(db.begin(&mut scratch).err(), Some(crate::BUSY));
    assert_eq!(take_pool_begin_failures(), 1);
    assert_eq!(take_pool_begin_failures(), 0);
    drop(exclusive);
    assert!(matches!(
        db.try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Removed { .. })
    ));
    let events = take_pool_timestamps();
    assert!(events.commit.unwrap() <= events.switch.unwrap());
    assert!(events.switch.unwrap() <= events.release.unwrap());
}

fn handoff<B: SegmentedBackend>() {
    let db = Db::<B>::try_new([0; WORDS], 1, budget::<B>()).unwrap();
    let mut growth = manager::<B>();
    let prepared = reserve(&db, &mut growth).prepare(&mut growth).unwrap();
    let address = prepared.cells.as_ptr();
    let table = &db.store.table;
    let old = table.acquire(false).unwrap();
    let first = old.snapshot;
    let mut scratch = B::scratch::<3, 0>();
    std::thread::scope(|scope| {
        scope
            .spawn(|| prepared.publish(&mut growth).result.unwrap())
            .join()
            .unwrap();
    });
    assert!(old.cell(6).is_none());
    assert_eq!(table.current().generation(), 1);
    // Advance a contention-driven clock if needed before checking the
    // generation mismatch itself.
    published(&db, address);
    assert_eq!(db.begin_pinned(&mut scratch, old).err(), Some(crate::BUSY));
    let mut tx = db.begin(&mut scratch).unwrap();
    assert_eq!(tx.read(PUBLISHED), Ok(2));
    assert_eq!(tx.read(WORDS + 6), Ok(0));
    tx.commit().unwrap();

    let old = table.acquire(false).unwrap();
    let second = old.snapshot;
    let tail = old.cell(6).unwrap();
    assert_eq!(&*tail as *const _, address);
    let need = Db::<B>::trim_bounds(2).unwrap();
    let mut trim = Db::<B>::trim_manager::<22, 7>(
        Policy::max_attempts(2)
            .unwrap()
            .with_instruction_budget(need.instructions),
        2,
    )
    .unwrap();
    let bytes = (6 * size_of::<B::Cell>()) as u64;
    let report = std::thread::scope(|scope| {
        scope
            .spawn(|| db.try_trim(&mut trim, Spare::None))
            .join()
            .unwrap()
    });
    assert_eq!(report.result, Ok(TrimOutcome::Retired { id: 1, bytes }));
    assert_eq!(db.storage_info().unwrap().retiring_bytes, bytes);
    assert_eq!(amount(&values(&db), USED_BYTES) + bytes, budget::<B>());
    assert_eq!(table.current().generation(), 2);
    assert_eq!(&*old.cell(6).unwrap() as *const _, address);
    assert_eq!(
        db.reserve(shortage(&db), &mut growth).result.unwrap_err(),
        InProgress
    );
    assert_eq!(db.try_trim(&mut trim, Spare::None).result, Err(InProgress));
    assert_eq!(db.try_reclaim(), Err(InProgress));
    drop(tail);
    assert_eq!(db.try_reclaim(), Err(InProgress));
    let mut tx = db.begin(&mut scratch).unwrap();
    assert_eq!(tx.read(PUBLISHED), Ok(1));
    assert_eq!(tx.read(WORDS + 6), Err(Fault::OutOfBounds));
    tx.abort();
    assert_eq!(db.begin_pinned(&mut scratch, old).err(), Some(crate::BUSY));
    // A registration delayed across a full K=1 -> 2 -> 1 cycle is stale.
    assert_eq!(table.register(first, false).err(), Some(crate::BUSY));
    let retained = table.acquire(false).unwrap();
    assert_eq!(
        db.try_reclaim(),
        Ok(Some(TrimOutcome::Removed { id: 1, bytes }))
    );
    assert_eq!(db.try_reclaim(), Ok(None));
    assert!(table.segments[1].cells.borrow().is_none());
    assert_eq!(db.storage_info().unwrap().retiring_bytes, 0);
    // Reuse the retained history at exactly the original byte limit, even
    // when a prepared re-addition was cancelled and has to be started over.
    let history = db.history.try_lock().unwrap()[1].as_ptr();
    let mut expected = values(&db);
    let right = reserve(&db, &mut growth);
    let state = values(&db);
    assert_eq!(amount(&state, RESERVED_BYTES), bytes);
    assert_eq!(amount(&state, USED_BYTES) + bytes, budget::<B>());
    let prepared = right.prepare(&mut growth).unwrap();
    assert!(prepared.fresh.is_none());
    let cancelled = prepared.cancel(&mut growth);
    assert_eq!(cancelled.cause, CancelCause::Requested);
    cancelled.result.unwrap();
    expected[EPOCH] += 1;
    assert_eq!(values(&db), expected);
    reserve(&db, &mut growth)
        .prepare(&mut growth)
        .unwrap()
        .publish(&mut growth)
        .result
        .unwrap();
    assert_eq!(db.history.try_lock().unwrap()[1].as_ptr(), history);
    assert_eq!((growth.probe.allocations, growth.probe.histories), (3, 1));
    let state = values(&db);
    assert_eq!(amount(&state, USED_BYTES), budget::<B>());
    assert_eq!(amount(&state, RESERVED_BYTES), 0);
    assert_eq!(table.register(second, false).err(), Some(crate::BUSY));
    assert!(retained.cell(6).is_none());
    assert_eq!(state[TABLE_GENERATION], 3);
    drop(retained);
    db.begin(&mut scratch).unwrap().commit().unwrap();
}

#[test]
fn validated_prefix_lives_until_cleanup_and_late_registration_cannot_revive_it() {
    handoff::<GlobalLock>();
    handoff::<stm_backends::SsStm>();
    handoff::<Tl2>();
    handoff::<Norec>();
    #[cfg(feature = "version32")]
    {
        handoff::<stm_backends::v32::SsStm>();
        handoff::<stm_backends::v32::Tl2>();
        handoff::<stm_backends::v32::Norec>();
    }
    handoff::<Dctl>();
    handoff::<Dcotl>();
    handoff::<Multiverse>();
    handoff::<TwoPlsf>();
}

#[test]
fn stale_attempt_cannot_commit_an_unrelated_write_after_trim() {
    type Owner = PoolStore<Tl2, 15, 2, 2, Words<2>>;
    let db = Owner::try_new([0; 15], 2, u64::MAX).unwrap();
    let mut scratch = Tl2::scratch::<2, 1>();
    let mut tx = db.begin(&mut scratch).unwrap();
    tx.write(0, 7).unwrap();
    let mut trim = Owner::trim_manager::<22, 7>(Policy::max_attempts(1).unwrap(), 2).unwrap();
    assert!(matches!(
        db.try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Retired { .. })
    ));
    assert_eq!(
        tx.commit(),
        Err(Fault::Conflict(ConflictReason::Validation))
    );
    assert!(db.try_reclaim().unwrap().is_some());
    let mut tx = db.begin(&mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(0));
    tx.write(0, 9).unwrap();
    tx.commit().unwrap();
    assert_eq!(db.into_values().unwrap().0[0], 9);
}

#[test]
fn failed_candidate_uses_last_generation_and_preserves_the_cancellable_right() {
    let mut db = Db::<Tl2>::try_new([0; WORDS], 1, budget::<Tl2>()).unwrap();
    *db.store.table.issued.get_mut().unwrap() = u32::MAX - 1;
    let mut growth = manager::<Tl2>();
    let prepared = reserve(&db, &mut growth).prepare(&mut growth).unwrap();
    let ptr = prepared.cells.as_ptr();
    let before = values(&db);
    growth.probe.inject = Some((0, Fault::Conflict(ConflictReason::Begin), 1));
    let report = prepared.publish(&mut growth);
    assert_eq!((report.attempts, report.conflicts), (2, 1));
    let failed = report.result.unwrap_err();
    assert_eq!(failed.error, TableGenerationExhausted);
    assert_eq!(failed.prepared.cells.as_ptr(), ptr);
    assert_eq!(values(&db), before);
    failed.prepared.park().unwrap();
    db.rebase().unwrap();
    let Some(Resumed::Prepared(prepared)) = db.resume_growth().unwrap() else {
        panic!()
    };
    let failed = prepared.publish(&mut growth).result.unwrap_err();
    assert_eq!(failed.error, TableGenerationExhausted);
    assert_eq!(failed.prepared.cells.as_ptr(), ptr);
    failed.prepared.cancel(&mut growth).result.unwrap();
    let mut trim = Db::<Tl2>::trim_manager::<22, 7>(Policy::max_attempts(1).unwrap(), 2).unwrap();
    let before = values(&db);
    assert_eq!(
        db.try_trim(&mut trim, Spare::None).result,
        Err(TableGenerationExhausted)
    );
    assert_eq!(values(&db), before);
    assert_eq!(before[RESERVED], 0);
    assert_eq!(before[EPOCH], 1);
    assert_eq!(before[TABLE_GENERATION], 0);
}

#[test]
fn forgotten_older_prefix_disallows_reset_and_resume_even_after_growth() {
    let mut db = Db::<Tl2>::try_new([0; WORDS], 1, budget::<Tl2>()).unwrap();
    let mut growth = manager::<Tl2>();
    std::mem::forget(db.store.table.acquire(false).unwrap());
    reserve(&db, &mut growth)
        .prepare(&mut growth)
        .unwrap()
        .publish(&mut growth)
        .result
        .unwrap();
    let before = values(&db);
    assert_eq!(db.rebase(), Err(RebaseError::Locked));
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Locked));
    assert_eq!(values(&db), before);
}

#[test]
fn forgotten_cell_alone_blocks_maintenance_and_physical_reclamation() {
    use stm_backends::model::SegmentFixture;
    let budget = budget::<Tl2>();
    let mut db = Db::<Tl2>::try_new([0; WORDS], 2, budget).unwrap();
    let guard = db.store.table.acquire(false).unwrap();
    let tail = guard.cell(db.store.width).unwrap();
    let address = &*tail as *const _;
    std::mem::forget(tail);
    drop(guard);
    assert_eq!(db.store.table.segments[1].users.load(SeqCst), 0);
    let before = values(&db);
    assert_eq!(db.rebase(), Err(RebaseError::Locked));
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Locked));
    assert_eq!(values(&db), before);

    let bytes = (db.store.width * size_of::<<Tl2 as SegmentedBackend>::Cell>()) as u64;
    let mut trim = Db::<Tl2>::trim_manager::<22, 7>(Policy::max_attempts(1).unwrap(), 2).unwrap();
    assert_eq!(
        db.try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Retired { id: 1, bytes })
    );
    let retired = Tl2::fixed_image(&db.store.fixed);
    assert_eq!(db.try_reclaim(), Err(InProgress));
    assert_eq!(db.rebase(), Err(RebaseError::Locked));
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Locked));
    assert_eq!(Tl2::fixed_image(&db.store.fixed), retired);
    let info = db.storage_info().unwrap();
    assert_eq!((info.published, info.retiring_bytes), (1, bytes));
    assert_eq!(
        amount(&values(&db), USED_BYTES) + info.retiring_bytes,
        budget
    );
    let slot = &db.store.table.segments[1];
    assert_eq!(slot.users.load(SeqCst), 0);
    assert_eq!(slot.cells.borrow().as_ref().unwrap().as_ptr(), address);
}

#[test]
fn saturated_pin_count_and_read_failure_do_not_leak_resources() {
    let mut db = Db::<GlobalLock>::try_new([0; WORDS], 0, budget::<GlobalLock>()).unwrap();
    let mut scratch = GlobalLock::scratch::<1, 0>();
    *db.store.table.empty_users.get_mut() = usize::MAX - 1;
    assert_eq!(db.begin(&mut scratch).err(), Some(crate::BUSY));
    assert_eq!(*db.store.table.empty_users.get_mut(), usize::MAX - 1);
    *db.store.table.empty_users.get_mut() = 0;
    assert_eq!(
        db.begin(&mut GlobalLock::scratch::<0, 0>()).err(),
        Some(BeginError::Fault(Fault::ReadFull))
    );
    assert_eq!(*db.store.table.empty_users.get_mut(), 0);
    db.begin(&mut scratch).unwrap().commit().unwrap();
}

#[test]
fn quiescent_owner_reclaims_before_reset_and_resumes_with_the_same_history() {
    let bytes = (6 * size_of::<<Tl2 as SegmentedBackend>::Cell>()) as u64;
    let mut db = Db::<Tl2>::try_new([0; WORDS], 2, budget::<Tl2>()).unwrap();
    let mut scratch = Tl2::scratch::<1, 1>();
    let mut tx = db.begin(&mut scratch).unwrap();
    tx.write(WORDS + 6, 10).unwrap();
    tx.commit().unwrap();
    let pinned = db.store.table.acquire(false).unwrap();
    let mut trim = Db::<Tl2>::trim_manager::<22, 7>(Policy::max_attempts(1).unwrap(), 2).unwrap();
    assert_eq!(
        db.try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Retired { id: 1, bytes })
    );
    drop(pinned);
    let before = values(&db);
    let info = db.storage_info().unwrap();
    assert_eq!(db.rebase(), Err(RebaseError::Mismatch));
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Mismatch));
    assert_eq!(db.storage_info().unwrap(), info);
    assert_eq!(values(&db), before);
    assert_eq!(
        db.try_reclaim(),
        Ok(Some(TrimOutcome::Removed { id: 1, bytes }))
    );
    db.rebase().unwrap();
    assert!(db.resume_growth().unwrap().is_none());
    assert_eq!(values(&db), before);
    let mut growth = manager::<Tl2>();
    reserve(&db, &mut growth)
        .prepare(&mut growth)
        .unwrap()
        .publish(&mut growth)
        .result
        .unwrap();
    let after = values(&db);
    assert_eq!(after[WORDS + 6], 10);
    assert_eq!(after[TABLE_GENERATION], 2);
}

#[test]
fn failed_publication_and_header_mismatch_preserve_the_parked_candidate() {
    use stm_backends::model::SegmentFixture;
    let mut db = Db::<Tl2>::try_new([0; WORDS], 1, budget::<Tl2>()).unwrap();
    let mut growth = manager::<Tl2>();
    let prepared = reserve(&db, &mut growth).prepare(&mut growth).unwrap();
    let address = prepared.cells.as_ptr();
    let mut scratch = Tl2::scratch::<1, 1>();
    let mut tx = db.begin(&mut scratch).unwrap();
    tx.write(TABLE_GENERATION, 1).unwrap();
    tx.commit().unwrap();
    let before = Tl2::fixed_image(&db.store.fixed);
    assert_eq!(db.begin(&mut scratch).err(), Some(crate::BUSY));
    let failed = prepared.publish(&mut growth).result.unwrap_err();
    assert_eq!(failed.error, Mismatch);
    failed.prepared.park().unwrap();
    assert_eq!(db.rebase(), Err(RebaseError::Mismatch));
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Mismatch));
    assert_eq!(Tl2::fixed_image(&db.store.fixed), before);
    assert!(db.store.table.segments[1].cells.borrow().is_none());
    // Restore the deliberate corruption via the private raw-store API.
    let mut tx = db.store.begin(&mut scratch).unwrap();
    tx.write(TABLE_GENERATION, 0).unwrap();
    tx.commit().unwrap();
    db.rebase().unwrap();
    let Some(Resumed::Prepared(prepared)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert_eq!(prepared.cells.as_ptr(), address);
    prepared.publish(&mut growth).result.unwrap();
    assert_eq!(values(&db)[TABLE_GENERATION], 2);
}
