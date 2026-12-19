#![forbid(unsafe_code)]

mod counter;
mod probe;

use counter::{Context, Stm, add};
use probe::Probe;
use stm::{ConflictReason, Counters, Error, Policy, Report};

fn counts(starts: u64, commits_tried: u64) -> Option<Counters> {
    Some(Counters {
        cas_attempts: Some(starts),
        validations: Some(commits_tried),
        scanned_entries: None,
    })
}

#[test]
fn binding_rejects_foreign_handles_before_begin() {
    // Any call to begin fails the test, even with a separate scratch.
    type NoStart = Probe<0, false>;
    let db = Stm::<NoStart, 1>::new([10]);
    let other = Stm::<NoStart, 1>::new([10]);
    assert!(matches!(db.tvar(1), Err(Error::OutOfBounds)));
    assert!(matches!(db.tvar(usize::MAX), Err(Error::OutOfBounds)));
    let foreign = other.tvar(0).unwrap();
    assert!(matches!(
        add::bind(&db, foreign, 7),
        Err(Error::ForeignStore)
    ));
    assert_eq!(db.into_values(), [10]);
    assert_eq!(other.into_values(), [10]);
}

#[test]
fn two_commit_conflicts_reuse_one_input_and_notify_only_on_success() {
    let exhausted = Error::RetryLimit {
        last: ConflictReason::Validation,
    };
    for (limit, result, notifications_expected) in [(3, Ok(27), 1), (2, Err(exhausted), 0)] {
        let db = Stm::<Probe<2>, 2>::new([10, 20]);
        let mut cx = Context::<Probe<2>, 1, 1>::new();
        let policy = Policy::max_attempts(limit).unwrap();
        let mut evaluations = 0;
        let mut notifications = 0;
        let call = add::bind(&db, db.tvar(1).unwrap(), {
            evaluations += 1;
            7 * evaluations
        })
        .unwrap();
        let report = call.run(&mut cx, policy);
        if report.result.is_ok() {
            notifications += 1;
        }
        assert_eq!(evaluations, 1);
        assert_eq!(notifications, notifications_expected);
        assert_eq!(
            report,
            Report {
                result,
                attempts: limit,
                conflicts: 2,
            }
        );
        assert_eq!(cx.take_counters(), counts(limit.into(), limit.into()));
        if result.is_err() {
            // A new handle observes neither of the rejected increments.
            let next = add::bind(&db, db.tvar(1).unwrap(), 1).unwrap();
            assert_eq!(
                next.run(&mut cx, policy),
                Report {
                    result: Ok(21),
                    attempts: 1,
                    conflicts: 0,
                }
            );
            assert_eq!(cx.take_counters(), counts(1, 1));
            assert_eq!(db.into_values(), [10, 21]);
        } else {
            assert_eq!(db.into_values(), [10, 27]);
        }
    }
}

#[test]
fn metered_short_path_gets_a_fresh_budget_on_retry() {
    let db = Stm::<Probe<2>, 1>::new([10]);
    let mut cx = Context::<Probe<2>, 1, 0>::new();
    let policy = Policy::max_attempts(3).unwrap().with_instruction_budget(4);
    let call = add::bind(&db, db.tvar(0).unwrap(), 0).unwrap();
    assert_eq!(
        call.run(&mut cx, policy),
        Report {
            result: Ok(10),
            attempts: 3,
            conflicts: 2,
        }
    );
    assert_eq!(cx.take_counters(), counts(3, 3));
    assert_eq!(db.into_values(), [10]);
}

#[test]
fn budget_is_checked_before_each_failing_access() {
    let db = Stm::<Probe, 1>::new([10]);
    let mut no_reads = Context::<Probe, 0, 1>::new();
    let mut no_writes = Context::<Probe, 1, 0>::new();
    let policy = Policy::max_attempts(3).unwrap();
    for (budget, expected) in [
        (0, Error::Budget),
        (1, Error::ReadFull),
        (4, Error::Budget),
        (5, Error::WriteFull),
    ] {
        let call = add::bind(&db, db.tvar(0).unwrap(), 1).unwrap();
        let policy = policy.with_instruction_budget(budget);
        let report = if budget < 2 {
            call.run(&mut no_reads, policy)
        } else {
            call.run(&mut no_writes, policy)
        };
        assert_eq!(report.result, Err(expected));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
    }
    assert_eq!(no_reads.take_counters(), counts(2, 0));
    assert_eq!(no_writes.take_counters(), counts(2, 0));
    assert_eq!(db.into_values(), [10]);
}

#[test]
fn body_faults_abort_once_and_allow_immediate_reuse() {
    let policy = Policy::max_attempts(3).unwrap();
    for (budget, delta, expected) in [
        (0, 1, Error::Budget),
        (3, 0, Error::Budget),
        (3, u32::MAX, Error::Budget),
        (4, u32::MAX, Error::Arithmetic),
        (5, 7, Error::Budget), // The return fails after a pending write.
        (6, u32::MAX, Error::Arithmetic),
    ] {
        let db = Stm::<Probe, 1>::new([10]);
        let mut cx = Context::<Probe, 1, 1>::new();
        let call = add::bind(&db, db.tvar(0).unwrap(), delta).unwrap();
        assert_eq!(
            call.run(&mut cx, policy.with_instruction_budget(budget)),
            Report {
                result: Err(expected),
                attempts: 1,
                conflicts: 0,
            }
        );
        assert_eq!(cx.take_counters(), counts(1, 0));
        let next = add::bind(&db, db.tvar(0).unwrap(), 1).unwrap();
        assert_eq!(
            next.run(&mut cx, policy.with_instruction_budget(6)).result,
            Ok(11)
        );
        assert_eq!(cx.take_counters(), counts(1, 1));
        assert_eq!(db.into_values(), [11]);
    }
}
