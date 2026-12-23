//! Observe publication at the notification boundary, including failures.
use super::*;
use crate::{GrowthPolicy, GrowthStatus};
use std::cell::Cell;
use stm::{
    RebaseError, SegmentedReport,
    segmented::{WaitGrow, WaitManage, WaitResume},
};
use stm_spi::Backend;

#[derive(Default)]
struct Observer<'a> {
    db: Option<&'a Db<Tl2>>,
    closed: Cell<bool>,
    count: Cell<u32>,
    published: Cell<usize>,
}

impl Notify for Observer<'_> {
    const ENABLED: bool = true;

    fn notify(&self) {
        if let Some(db) = self.db {
            // These locks cannot be acquired until publication is complete.
            self.published.set(db.storage_info().unwrap().published);
            assert!(db.history.try_lock().is_ok());
        }
        self.count.set(self.count.get() + 1);
    }
    fn close(&self) {
        self.closed.set(true);
    }
    fn reopen(&mut self) {
        self.closed.set(false);
    }
    fn is_closed(&self) -> bool {
        self.closed.get()
    }
    fn is_idle(&self) -> bool {
        true
    }
}

#[test]
fn notify_at_reservation_and_publication_but_not_read_only_checks_or_reclamation() {
    let db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
    let watch = Observer {
        db: Some(&db),
        ..Observer::default()
    };
    let view = db.wait_management(&watch);
    let mut cx = manager::<Tl2>();
    let right = view
        .reserve(shortage(&db), &mut cx)
        .result
        .unwrap()
        .unwrap();
    assert_eq!((watch.count.get(), watch.published.get()), (1, 1));
    let prepared = right.prepare(&mut cx).unwrap();
    assert_eq!(watch.count.get(), 1);
    prepared.publish(&mut cx).result.unwrap();
    assert_eq!((watch.count.get(), watch.published.get()), (2, 2));
    assert!(
        view.reserve(shortage(&db), &mut cx)
            .result
            .unwrap()
            .is_none()
    );
    assert_eq!(watch.count.get(), 2);

    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let mut trim = view.trim_manager::<32, 16>(policy, 2).unwrap();
    let mut scratch = Tl2::scratch::<1, 0>();
    let reader = db.begin(&mut scratch).unwrap();
    assert!(matches!(
        view.try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Retired { .. })
    ));
    assert_eq!((watch.count.get(), watch.published.get()), (3, 1));
    reader.abort();
    assert!(view.try_reclaim().unwrap().is_some());
    assert_eq!(watch.count.get(), 3);
    assert!(matches!(
        view.try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Removed { .. })
    ));
    assert_eq!((watch.count.get(), watch.published.get()), (4, 0));
}

#[test]
fn closing_rejects_work_through_existing_views_and_reserved_rights() {
    let db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
    let watch = Observer::default();
    let view = db.wait_management(&watch);
    let mut cx = manager::<Tl2>();
    let right = view
        .reserve(shortage(&db), &mut cx)
        .result
        .unwrap()
        .unwrap();
    watch.close();
    let before = values(&db);
    let rejected = view.reserve(shortage(&db), &mut cx);
    assert_eq!(rejected.attempts, 0);
    assert_eq!(rejected.result.unwrap_err(), InProgress);
    assert_eq!(view.try_reclaim(), Err(InProgress));
    let cancel = right.prepare(&mut cx).unwrap_err();
    assert_eq!(cx.probe.allocations, 0);
    assert_eq!(cancel.cause, CancelCause::Initialization(InProgress));
    assert_eq!(cancel.attempts, 0);
    let pending = cancel.result.unwrap_err();
    assert_eq!(pending.error, InProgress);
    assert!(pending.pending.park().is_ok());
    assert_eq!(watch.count.get(), 1);
    assert_eq!(values(&db), before);
}

#[test]
fn failed_preparation_notifies_only_when_cancellation_commits() {
    let mut db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
    let mut watch = Observer::default();
    let mut cx = manager::<Tl2>();
    cx.probe.deny_allocation = true;
    cx.probe.on_prepare = Some((0, Fault::VersionExhausted, 1));
    let run = db.wait_grow(
        &watch,
        || SegmentedReport::<()> {
            result: Err(shortage(&db)),
            attempts: 1,
            conflicts: 0,
        },
        &mut cx,
        GrowthPolicy {
            max_additions: 1,
            max_resubmissions: 1,
        },
    );
    let GrowthStatus::Prepare(report) = run.status else {
        panic!()
    };
    assert_eq!(report.cause, CancelCause::Allocation);
    let failure = report.result.unwrap_err();
    assert_eq!(failure.error, Stm(Error::VersionExhausted));
    assert_eq!(watch.count.get(), 1);
    watch.close();
    let retry = failure.pending.resume(&mut cx);
    assert_eq!(retry.attempts, 0);
    let failure = retry.result.unwrap_err();
    assert_eq!(failure.error, InProgress);
    assert!(failure.pending.park().is_ok());
    db.rebase().unwrap();
    assert_eq!(db.wait_resume(&watch).err(), Some(RebaseError::NotRebased));
    watch.reopen();
    let Some(Resumed::Cancel(right)) = db.wait_resume(&watch).unwrap() else {
        panic!()
    };
    right.resume(&mut cx).result.unwrap();
    assert_eq!(watch.count.get(), 2);
    assert_eq!(values(&db)[RESERVED], 0);
}
