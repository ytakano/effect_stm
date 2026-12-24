//! Exercise fault boundaries in the executor using the owner's private SPI.
use super::*;
use crate::{Counts, GrowthPolicy, GrowthStatus};
use stm::{SegmentedReport, segmented::Grow};

const LIMITS: GrowthPolicy = GrowthPolicy {
    max_additions: 1,
    max_resubmissions: 1,
};

fn full(db: &Db<Tl2>) -> SegmentedReport<()> {
    SegmentedReport {
        result: Err(shortage(db)),
        attempts: 1,
        conflicts: 0,
    }
}

#[test]
fn allocation_failure_preserves_cancel_right_and_budget_through_maintenance() {
    for inject in [false, true] {
        let mut db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
        let before = values(&db);
        let mut manager = manager::<Tl2>();
        manager.probe.deny_allocation = true;
        if inject {
            manager.probe.on_prepare = Some((0, Fault::Conflict(ConflictReason::Begin), 2));
        }
        let run = db.grow(|| full(&db), &mut manager, LIMITS);
        assert_eq!(run.user, full(&db));
        assert_eq!((run.additions, run.resubmissions), (0, 0));
        assert_eq!(
            run.user_counts,
            Counts {
                attempts: 1,
                conflicts: 0
            }
        );
        let GrowthStatus::Prepare(cancel) = run.status else {
            panic!("missing cancellation")
        };
        assert_eq!(cancel.cause, CancelCause::Allocation);
        if inject {
            assert_eq!(
                run.management_counts,
                Counts {
                    attempts: 3,
                    conflicts: 2
                }
            );
            let failure = cancel.result.unwrap_err();
            assert_eq!(
                failure.error,
                Stm(Error::RetryLimit {
                    last: ConflictReason::Begin
                })
            );
            let reserved = values(&db);
            assert_eq!(
                amount(&reserved, RESERVED_BYTES),
                budget::<Tl2>() - amount(&before, USED_BYTES)
            );
            assert!(failure.pending.park().is_ok());
            db.rebase().unwrap();
            assert_eq!(values(&db), reserved);
            let Some(Resumed::Cancel(right)) = db.resume_growth().unwrap() else {
                panic!("lost cancellation")
            };
            let done = right.resume(&mut manager);
            assert_eq!(done.cause, CancelCause::Allocation);
            done.result.unwrap();
        } else {
            assert_eq!(
                run.management_counts,
                Counts {
                    attempts: 2,
                    conflicts: 0
                }
            );
            cancel.result.unwrap();
        }
        let mut expected = before;
        expected[EPOCH] = 1;
        assert_eq!(values(&db), expected);
        reserve(&db, &mut manager)
            .prepare(&mut manager)
            .unwrap()
            .publish(&mut manager)
            .result
            .unwrap();
        assert_eq!(values(&db)[PUBLISHED], 2);
    }
}

#[test]
fn publication_failure_preserves_one_allocation_for_retry_or_cancellation() {
    for cancel in [false, true] {
        let mut db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
        let mut manager = manager::<Tl2>();
        manager.probe.on_prepare = Some((0, Fault::Conflict(ConflictReason::Begin), 2));
        let run = db.grow(|| full(&db), &mut manager, LIMITS);
        assert_eq!(run.user, full(&db));
        assert_eq!((run.additions, run.resubmissions), (0, 0));
        assert_eq!(
            run.management_counts,
            Counts {
                attempts: 3,
                conflicts: 2
            }
        );
        let GrowthStatus::Publish(failure) = run.status else {
            panic!("missing prepared segment")
        };
        assert_eq!(
            failure.error,
            Stm(Error::RetryLimit {
                last: ConflictReason::Begin
            })
        );
        let address = failure.prepared.cells.as_ptr();
        let reserved = values(&db);
        assert_eq!(reserved[PUBLISHED], 1);
        assert_eq!(
            amount(&reserved, USED_BYTES) + amount(&reserved, RESERVED_BYTES),
            budget::<Tl2>()
        );
        let cause = CancelCause::Publication(failure.error);
        failure.prepared.park().unwrap();
        db.rebase().unwrap();
        assert_eq!(values(&db), reserved);
        let Some(Resumed::Prepared(right)) = db.resume_growth().unwrap() else {
            panic!("lost prepared segment")
        };
        assert_eq!(address, right.cells.as_ptr());
        if cancel {
            let done = right.cancel(&mut manager);
            assert_eq!(done.cause, cause);
            done.result.unwrap();
            assert_eq!(amount(&values(&db), RESERVED_BYTES), 0);
            reserve(&db, &mut manager)
                .cancel(&mut manager)
                .result
                .unwrap();
        } else {
            right.publish(&mut manager).result.unwrap();
            published(&db, address);
        }
        assert_eq!(manager.probe.allocations, 1);
    }
}

#[test]
fn recheck_after_another_publication_needs_no_addition_allowance() {
    let db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
    let mut first = true;
    let mut manager = manager::<Tl2>();
    let run = db.grow(
        || {
            if std::mem::take(&mut first) {
                let stopped = full(&db);
                let mut other = super::manager::<Tl2>();
                reserve(&db, &mut other)
                    .prepare(&mut other)
                    .unwrap()
                    .publish(&mut other)
                    .result
                    .unwrap();
                stopped
            } else {
                SegmentedReport {
                    result: Ok(()),
                    attempts: 2,
                    conflicts: 1,
                }
            }
        },
        &mut manager,
        GrowthPolicy {
            max_additions: 0,
            ..LIMITS
        },
    );
    assert!(matches!(run.status, GrowthStatus::Complete));
    assert_eq!((run.additions, run.resubmissions), (0, 1));
    assert_eq!(
        run.user_counts,
        Counts {
            attempts: 3,
            conflicts: 1
        }
    );
    assert_eq!(
        run.management_counts,
        Counts {
            attempts: 1,
            conflicts: 0
        }
    );
    assert_eq!(manager.probe.allocations, 0);
}
