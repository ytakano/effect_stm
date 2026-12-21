#![forbid(unsafe_code)]

use stm::stm_module;
include!("counter/mod.rs");
mod probe;

use counter::{Context, Layout, Stm, add};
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
    let db = Stm::<NoStart>::with_layout(Layout::fixed::<u32, 1>([10])).unwrap();
    let other = Stm::<NoStart>::with_layout(Layout::fixed::<u32, 1>([10])).unwrap();
    assert!(matches!(db.values().at(1), Err(Error::OutOfBounds)));
    assert!(matches!(
        db.values().at(usize::MAX),
        Err(Error::OutOfBounds)
    ));
    let foreign = other.values().at(0).unwrap();
    assert!(matches!(
        add::bind(&db, foreign, 7),
        Err(Error::ForeignStore)
    ));
    assert_eq!(db.into_values(), [10]);
    assert_eq!(other.into_values(), [10]);
}

#[test]
fn c04_two_commit_conflicts_reuse_one_input_and_notify_only_on_success() {
    let exhausted = Error::RetryLimit {
        last: ConflictReason::Validation,
    };
    for (limit, result, notifications_expected) in [(3, Ok(27), 1), (2, Err(exhausted), 0)] {
        let db = Stm::<Probe<2>>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
        let mut cx = Context::<Probe<2>, 1, 1>::new();
        let policy = Policy::max_attempts(limit).unwrap();
        let mut evaluations = 0;
        let mut notifications = 0;
        let call = add::bind(&db, db.values().at(1).unwrap(), {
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
            let next = add::bind(&db, db.values().at(1).unwrap(), 1).unwrap();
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
    let db = Stm::<Probe<2>>::with_layout(Layout::fixed::<u32, 1>([10])).unwrap();
    let mut cx = Context::<Probe<2>, 1, 0>::new();
    let policy = Policy::max_attempts(3).unwrap().with_instruction_budget(4);
    let call = add::bind(&db, db.values().at(0).unwrap(), 0).unwrap();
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
    let db = Stm::<Probe>::with_layout(Layout::fixed::<u32, 1>([10])).unwrap();
    let mut no_reads = Context::<Probe, 0, 1>::new();
    let mut no_writes = Context::<Probe, 1, 0>::new();
    let policy = Policy::max_attempts(3).unwrap();
    for (budget, expected) in [
        (0, Error::Budget),
        (1, Error::ReadFull),
        (4, Error::Budget),
        (5, Error::WriteFull),
    ] {
        let call = add::bind(&db, db.values().at(0).unwrap(), 1).unwrap();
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
        let db = Stm::<Probe>::with_layout(Layout::fixed::<u32, 1>([10])).unwrap();
        let mut cx = Context::<Probe, 1, 1>::new();
        let call = add::bind(&db, db.values().at(0).unwrap(), delta).unwrap();
        assert_eq!(
            call.run(&mut cx, policy.with_instruction_budget(budget)),
            Report {
                result: Err(expected),
                attempts: 1,
                conflicts: 0,
            }
        );
        assert_eq!(cx.take_counters(), counts(1, 0));
        let next = add::bind(&db, db.values().at(0).unwrap(), 1).unwrap();
        assert_eq!(
            next.run(&mut cx, policy.with_instruction_budget(6)).result,
            Ok(11)
        );
        assert_eq!(cx.take_counters(), counts(1, 1));
        assert_eq!(db.into_values(), [11]);
    }
}

#[test]
fn nested_scopes_and_mixed_arguments_share_the_same_store() {
    let db = Stm::<Probe>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
    let other = Stm::<Probe>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
    let mut cx = Context::<Probe, 2, 1>::new();
    let policy = Policy::max_attempts(2).unwrap();
    assert!(matches!(
        counter::nested::bind(
            &db,
            db.values().at(0).unwrap(),
            1,
            other.values().at(1).unwrap()
        ),
        Err(Error::ForeignStore)
    ));
    for (state, result) in [(1, 20), (9, 10), (2, 3)] {
        let call = counter::nested::bind(
            &db,
            db.values().at(0).unwrap(),
            state,
            db.values().at(1).unwrap(),
        )
        .unwrap();
        assert_eq!(call.run(&mut cx, policy).result, Ok(result));
    }
    let call = counter::usize::bind(&db).unwrap();
    assert_eq!(call.run(&mut cx, policy).result, Err(Error::WouldBlock));
    assert_eq!(cx.take_counters(), counts(4, 3));
    assert_eq!(db.into_values(), [3, 20]);
}

#[test]
fn long_bind_preserves_positional_arguments() -> Result<(), Error> {
    let db = Stm::<Probe>::with_layout(Layout::fixed::<u32, 3>([0; 3])).unwrap();
    let mut cx = Context::<Probe, 0, 3>::new();
    let call = counter::write_three::bind(
        &db,
        db.values().at(2)?,
        17,
        db.values().at(0)?,
        23,
        db.values().at(1)?,
        5,
        db.values().at(2)?,
    )?;
    assert_eq!(call.run(&mut cx, Policy::max_attempts(1)?).result, Ok(17));
    assert_eq!(db.into_values(), [23, 5, 17]);
    Ok(())
}

stm_module! {
    pub mod helpers {
        pub transaction observe(cell:Var<u32>) -> u32 { read(cell) }
        pub transaction run(cell:Var<u32>, n:u32) -> u32 {
            let x = outer(cell, n);
            if n == 0 { save(cell, x); }
            x + 1
        }

        pub transaction fail_after_write(cell:Var<u32>, n:u32) -> u32 {
            if n == 0 { return stop(cell); }
            save(cell, n);
            wait();
        }

        fn stop(cell:Var<u32>) -> u32 {
            save(cell, 7);
            fail()
        }
        fn fail() -> u32 { abort(7); }
        fn wait() -> u32 { retry(); }

        pub transaction ordered(cell:Var<u32>) -> u32 {
            first(save(cell, 2), save(cell, 3))
        }
        fn first(a:u32,b:u32) -> u32 { a }

        fn outer(c:Var<u32>, v:u32) -> u32 {
            let x = save(c, v);
            if (x < 2) { return (x + 10); }
            check(x < 4);
            read(c)
        }

        fn save(c:Var<u32>, v:u32) -> u32 {
            write(c, v);
            if v == 0 { return 1; }
            v
        }
    }
}

#[test]
fn inline_returns_resume_the_caller_and_check_rolls_back_the_attempt() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let db = helpers::Stm::<Probe>::with_layout(helpers::Layout::fixed::<u32, 1>([42])).unwrap();
    let mut cx = helpers::Context::<Probe, 1, 1>::new();
    let k = helpers::run::K;
    assert_eq!(k, 21);
    let run = |cx: &mut _, n, budget| {
        helpers::run::bind(&db, db.values().at(0).unwrap(), n)
            .unwrap()
            .run(cx, policy.with_instruction_budget(budget))
    };
    // The longest structural path includes both a late return from outer
    // and a second save. For n=0 the early return skips two instructions.
    for (n, budget, result, stored) in [
        (4, k, Err(Error::WouldBlock), 42),
        (4, 9, Err(Error::Budget), 42),
        (4, 10, Err(Error::WouldBlock), 42),
        (1, k - 1, Ok(12), 1),
        (2, k, Ok(3), 2),
        (0, 18, Err(Error::Budget), 2),
        (0, 19, Ok(12), 11),
        (0, k, Ok(12), 11),
    ] {
        assert_eq!(
            run(&mut cx, n, budget),
            Report {
                result,
                attempts: 1,
                conflicts: 0
            }
        );
        let read = helpers::observe::bind(&db, db.values().at(0)?)?;
        assert_eq!(read.run(&mut cx, policy).result, Ok(stored));
    }
    assert_eq!(db.into_values(), [11]);
    Ok(())
}

#[test]
fn nested_terminal_helpers_charge_each_entry_and_discard_writes() -> Result<(), Error> {
    let db = helpers::Stm::<Probe>::with_layout(helpers::Layout::fixed::<u32, 1>([42])).unwrap();
    let mut cx = helpers::Context::<Probe, 1, 1>::new();
    let policy = Policy::max_attempts(2)?;
    assert_eq!(helpers::fail_after_write::K, 10);
    for (n, budget, fault) in [
        (0, 9, Error::Budget),
        (0, 10, Error::Aborted(7)),
        (1, 8, Error::Budget),
        (1, 9, Error::WouldBlock),
    ] {
        let call = helpers::fail_after_write::bind(&db, db.values().at(0)?, n)?;
        assert_eq!(
            call.run(&mut cx, policy.with_instruction_budget(budget)),
            Report {
                result: Err(fault),
                attempts: 1,
                conflicts: 0
            }
        );
        let read = helpers::observe::bind(&db, db.values().at(0)?)?;
        assert_eq!(read.run(&mut cx, policy).result, Ok(42));
    }
    use probe::{Event::*, TRACE};
    TRACE.set(Some(Vec::new()));
    let call = helpers::ordered::bind(&db, db.values().at(0)?)?;
    assert_eq!(call.run(&mut cx, policy).result, Ok(2));
    assert_eq!(
        TRACE.take().unwrap(),
        [Begin, Write(0, 2), Write(0, 3), Commit]
    );
    assert_eq!(db.into_values(), [3]);
    Ok(())
}
