#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;

mod probe;

use probe::{Event::*, Probe, TRACE};
use stm::{Backend, Error, Fault, Policy, Report, stm_module};

stm_module! {
    pub mod ops {
        pub transaction constant() -> u32 { 42 }

        pub transaction observe(x: Var<u32>, y: Var<u32>) -> u32 {
            let first = read(x);
            let second = read(y);
            if first == second { return first; }
            abort(1);
        }

        pub transaction overwrite(x: Var<u32>, y: Var<u32>) -> u32 {
            write(x, 31);
            let first = read(y);
            write(y, 32);
            if first == 31 { return read(x); }
            abort(2);
        }

        pub transaction update(x: Var<u32>, y: Var<u32>) -> u32 {
            let old = read(x);
            write(x, old + 1);
            read(y)
        }

        pub transaction update_twice(x: Var<u32>) -> u32 {
            let old = read(x);
            write(x, old + 1);
            write(x, old + 2);
            read(x)
        }

        pub transaction pair(x: Var<u32>, y: Var<u32>) -> u32 {
            write(x, 41);
            write(y, 42);
            read(x)
        }

        pub transaction stop(x: Var<u32>, mode: u32) -> u32 {
            write(x, 99);
            if mode == 0 { abort(7); }
            if mode == 1 { retry(); }
            if mode == 3 { return mode - 4; }
            read(x)
        }
    }
}

use ops::{Context, Layout, Stm, constant, observe, overwrite, pair, stop, update};

fn once(result: Result<u32, Error>) -> Report<u32> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

#[cfg(feature = "ss-stm")]
#[test]
fn ss_stm_fixed_store_contract() -> Result<(), Error> {
    fn check<B: Backend>() -> Result<(), Error> {
        aliases::<B>()?;
        zero_capacity::<B>()?;
        full_logs::<B>()?;
        nonconflicts::<B>()
    }
    check::<stm_backends::SsStm>()?;
    check::<stm_backends::SsStmLate>()?;
    check::<stm_backends::SsStmReadBackoff>()?;
    check::<stm_backends::SsStmWriteBackoff>()?;
    check::<stm_backends::SsStmBothBackoff>()?;
    check::<stm_backends::SsStmAdaptive>()?;
    check::<stm_backends::SsStmPrime>()?;
    check::<stm_backends::SsStmDouble>()?;
    check::<stm_backends::SsStmDoubleConflict>()?;
    check::<stm_backends::SsStmMultiCellDouble>()?;
    check::<stm_backends::SsStmDoublePrime>()?;
    check::<stm_backends::SsStmPrimeTable>()
}

#[test]
fn multi_write_backoff_is_opt_in_and_only_between_cleaned_up_attempts() -> Result<(), Error> {
    use stm::ConflictReason::{Begin as Start, Validation, WriteLock};
    type B = Probe<1, true, true, true>;
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
    let mut cx = Context::<B, 0, 2>::new();
    let call = || pair::bind(&db, db.values().at(0)?, db.values().at(1)?);
    let policy = Policy::max_attempts(3)?.with_instruction_budget(pair::K);
    TRACE.set(Some(Vec::new()));
    let report = call()?.run(&mut cx, policy);
    assert_eq!((report.attempts, report.conflicts), (3, 3));
    assert_eq!(report.result, Err(Error::RetryLimit { last: Validation }));
    assert_eq!(
        TRACE.take().unwrap(),
        [
            Begin,
            Record(Err(Fault::Conflict(Start))),
            Backoff(Start, 1),
            Begin,
            Write(0, 41),
            WriteConflict(1, 42),
            Abort,
            Record(Err(Fault::Conflict(WriteLock))),
            Backoff(WriteLock, 2),
            Begin,
            Write(0, 41),
            Write(1, 42),
            Read(0, 41),
            Commit,
            Record(Err(Fault::Conflict(Validation))),
        ]
    );
    // A failed commit and a metered abort must leave both cells untouched.
    TRACE.set(Some(Vec::new()));
    assert_eq!(
        call()?.run(&mut cx, policy.with_instruction_budget(0)),
        once(Err(Error::Budget))
    );
    assert_eq!(TRACE.take().unwrap(), [Begin, Abort]);
    assert_eq!(db.into_values(), [10, 20]);
    let next = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
    TRACE.set(Some(Vec::new()));
    let retry = pair::bind(&next, next.values().at(0)?, next.values().at(1)?)?;
    assert_eq!(retry.run(&mut cx, policy), once(Ok(41)));
    assert_eq!(TRACE.take().unwrap().last(), Some(&Record(Ok(()))));
    assert_eq!(next.into_values(), [41, 42]);

    type Legacy = Probe<1>;
    let legacy = Stm::<Legacy>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
    let call = pair::bind(&legacy, legacy.values().at(0)?, legacy.values().at(1)?)?;
    TRACE.set(Some(Vec::new()));
    let result = call.run(&mut Context::<Legacy, 0, 2>::new(), policy);
    assert_eq!(
        (result.attempts, result.conflicts, result.result),
        (2, 1, Ok(41))
    );
    assert!(
        !TRACE
            .take()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Record(_) | Backoff(..)))
    );
    Ok(())
}

#[test]
fn generated_backoff_runs_only_between_eligible_attempts() -> Result<(), Error> {
    use stm::ConflictReason;
    type B = Probe<2, true, true>;
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([10, u32::MAX])).unwrap();
    let mut cx = Context::<B, 1, 1>::new();
    let policy = Policy::max_attempts(3)?.with_instruction_budget(update::K);
    let call = |i| update::bind(&db, db.values().at(i)?, db.values().at(i)?);
    cx.seed_backoff(u32::MAX);
    TRACE.set(Some(Vec::new()));
    let report = call(0)?.run(&mut cx, policy);
    assert_eq!((report.attempts, report.conflicts), (3, 3));
    assert_eq!(
        report.result,
        Err(Error::RetryLimit {
            last: ConflictReason::Validation
        })
    );
    assert_eq!(call(0)?.run(&mut cx, policy), once(Ok(11)));
    assert_eq!(call(1)?.run(&mut cx, policy), once(Err(Error::Arithmetic)));
    assert_eq!(
        TRACE.take().unwrap(),
        [
            Begin,
            Seeded(u32::MAX),
            Record(Err(Fault::Conflict(ConflictReason::Begin))),
            Backoff(ConflictReason::Begin, 1),
            Begin,
            Read(0, 10),
            Write(0, 11),
            Read(0, 11),
            Commit,
            Record(Err(Fault::Conflict(ConflictReason::Validation))),
            Backoff(ConflictReason::Validation, 2),
            Begin,
            Read(0, 10),
            Write(0, 11),
            Read(0, 11),
            Commit,
            Record(Err(Fault::Conflict(ConflictReason::Validation))),
            Begin,
            Read(0, 10),
            Write(0, 11),
            Read(0, 11),
            Commit,
            Record(Ok(())),
            Begin,
            Read(1, u32::MAX),
            Abort,
            Record(Err(Fault::Arithmetic)),
        ]
    );
    // A metered attempt retries after a failed start without a delay.
    TRACE.set(Some(Vec::new()));
    let report = call(0)?.run(
        &mut Context::<B, 1, 1>::new(),
        policy.with_instruction_budget(0),
    );
    assert_eq!(
        (report.attempts, report.conflicts, report.result),
        (2, 1, Err(Error::Budget))
    );
    assert_eq!(TRACE.take().unwrap(), [Begin, Begin, Abort]);
    // A read-only request neither trains the worker nor delays its retry.
    TRACE.set(Some(Vec::new()));
    let report = constant::bind(&db)?.run(&mut Context::<B, 1, 1>::new(), policy);
    assert_eq!((report.attempts, report.conflicts), (3, 3));
    assert_eq!(TRACE.take().unwrap(), [Begin, Begin, Commit, Begin, Commit]);
    assert_eq!(db.into_values(), [11, u32::MAX]);
    Ok(())
}

#[test]
fn generated_backoff_follows_abort_on_a_body_conflict() -> Result<(), Error> {
    use ops::update_twice;
    use stm::ConflictReason;
    type B = Probe<0, true, true>;
    assert_eq!(update_twice::WRITE_BOUND, 1);
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 1>([10])).unwrap();
    let mut cx = Context::<B, 1, 1>::new();
    let policy = Policy::max_attempts(3)?;
    let x = db.values().at(0)?;
    TRACE.set(Some(Vec::new()));
    let report = update_twice::bind(&db, x)?.run(&mut cx, policy);
    assert_eq!(
        (report.attempts, report.conflicts, report.result),
        (3, 2, Ok(12))
    );
    assert_eq!(
        TRACE.take().unwrap(),
        [
            Begin,
            Record(Err(Fault::Conflict(ConflictReason::Begin))),
            Backoff(ConflictReason::Begin, 1),
            Begin,
            Read(0, 10),
            Write(0, 11),
            WriteConflict(0, 12),
            Abort,
            Record(Err(Fault::Conflict(ConflictReason::WriteLock))),
            Backoff(ConflictReason::WriteLock, 2),
            Begin,
            Read(0, 10),
            Write(0, 11),
            Write(0, 12),
            Read(0, 12),
            Commit,
            Record(Ok(())),
        ]
    );
    let reuse = update_twice::bind(&db, db.values().at(0)?)?.run(&mut cx, policy);
    assert_eq!(reuse, once(Ok(14)));
    assert_eq!(db.into_values(), [14]);
    Ok(())
}

fn aliases<B: Backend>() -> Result<(), Error> {
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 1>([10])).unwrap();
    let policy = Policy::max_attempts(3)?;
    let mut reads = Context::<B, 1, 0>::new();
    let mut writes = Context::<B, 0, 1>::new();
    let call = observe::bind(&db, db.values().at(0)?, db.values().at(0)?)?;
    assert_eq!(call.run(&mut reads, policy), once(Ok(10)));
    let call = overwrite::bind(&db, db.values().at(0)?, db.values().at(0)?)?;
    assert_eq!(call.run(&mut writes, policy), once(Ok(32)));
    assert_eq!(db.into_values(), [32]);
    Ok(())
}

#[test]
fn c02_aliases_repeat_shared_reads_and_overwrite_without_a_shared_read() -> Result<(), Error> {
    backends::for_backends!(B => aliases::<B>()?);
    Ok(())
}

fn zero_capacity<B: Backend>() -> Result<(), Error> {
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
    let mut cx = Context::<B, 0, 0>::new();
    let policy = Policy::max_attempts(3)?;
    let read = observe::bind(&db, db.values().at(0)?, db.values().at(0)?)?;
    assert_eq!(read.run(&mut cx, policy), once(Err(Error::ReadFull)));
    assert_eq!(constant::bind(&db)?.run(&mut cx, policy), once(Ok(42)));
    let write = pair::bind(&db, db.values().at(0)?, db.values().at(1)?)?;
    assert_eq!(write.run(&mut cx, policy), once(Err(Error::WriteFull)));
    assert_eq!(constant::bind(&db)?.run(&mut cx, policy), once(Ok(42)));
    // A read entry does not grant write capacity, even for the same slot.
    let mut reads = Context::<B, 1, 0>::new();
    let call = update::bind(&db, db.values().at(0)?, db.values().at(0)?)?;
    assert_eq!(call.run(&mut reads, policy), once(Err(Error::WriteFull)));
    let next = observe::bind(&db, db.values().at(0)?, db.values().at(0)?)?;
    assert_eq!(next.run(&mut reads, policy), once(Ok(10)));
    assert_eq!(db.into_values(), [10, 20]);
    Ok(())
}

#[test]
fn c03_zero_capacity_distinguishes_reads_and_writes() -> Result<(), Error> {
    backends::for_backends!(B => zero_capacity::<B>()?);
    Ok(())
}

fn full_logs<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 1, 1>::new();
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
    // Updating x must not free its read entry for a different shared read.
    let call = update::bind(&db, db.values().at(0)?, db.values().at(1)?)?;
    assert_eq!(call.run(&mut cx, policy), once(Err(Error::ReadFull)));
    let next = update::bind(&db, db.values().at(0)?, db.values().at(0)?)?;
    assert_eq!(next.run(&mut cx, policy), once(Ok(11)));
    assert_eq!(db.into_values(), [11, 20]);

    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
    let call = pair::bind(&db, db.values().at(0)?, db.values().at(1)?)?;
    assert_eq!(call.run(&mut cx, policy), once(Err(Error::WriteFull)));
    // Reuse the write log for a different slot, leaving the failed write observable if leaked.
    let next = update::bind(&db, db.values().at(1)?, db.values().at(1)?)?;
    assert_eq!(next.run(&mut cx, policy), once(Ok(21)));
    assert_eq!(db.into_values(), [10, 21]);

    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([10, 20])).unwrap();
    let overwrite = pair::bind(&db, db.values().at(0)?, db.values().at(0)?)?;
    assert_eq!(overwrite.run(&mut cx, policy), once(Ok(42)));
    assert_eq!(db.into_values(), [42, 20]);
    Ok(())
}

#[test]
fn c03_full_logs_reject_only_new_slots_and_allow_immediate_reuse() -> Result<(), Error> {
    backends::for_backends!(B => full_logs::<B>()?);
    Ok(())
}

fn nonconflicts<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 1, 1>::new();
    for (mode, budget, error) in [
        (0, stop::K, Error::Aborted(7)),
        (1, stop::K, Error::WouldBlock),
        (3, stop::K, Error::Arithmetic),
        (2, 0, Error::Budget),
        (2, stop::K - 1, Error::Budget),
    ] {
        let db = Stm::<B>::with_layout(Layout::fixed::<u32, 1>([10])).unwrap();
        let call = stop::bind(&db, db.values().at(0)?, mode)?;
        assert_eq!(
            call.run(&mut cx, policy.with_instruction_budget(budget)),
            once(Err(error))
        );
        let next = update::bind(&db, db.values().at(0)?, db.values().at(0)?)?;
        assert_eq!(next.run(&mut cx, policy), once(Ok(11)));
        assert_eq!(db.into_values(), [11]);
    }
    Ok(())
}

#[test]
fn c08_abort_would_block_and_budget_discard_writes_without_retry() -> Result<(), Error> {
    backends::for_backends!(B => nonconflicts::<B>()?);
    Ok(())
}

#[test]
fn c08_abort_is_explicit_and_budget_stops_before_the_next_operation() -> Result<(), Error> {
    TRACE.set(Some(Vec::with_capacity(50)));
    nonconflicts::<Probe>()?;
    let events = TRACE.take().unwrap();
    let mut trace = events.as_slice();
    for failure in [
        &[Begin, Write(0, 99), Abort][..],
        &[Begin, Write(0, 99), Abort],
        &[Begin, Write(0, 99), Abort],
        &[Begin, Abort],
        &[Begin, Write(0, 99), Read(0, 99), Abort],
    ] {
        assert_eq!(&trace[..failure.len()], failure);
        trace = &trace[failure.len()..];
        let reuse = [
            Begin,
            Read(0, 10),
            Write(0, 11),
            Read(0, 11),
            Commit,
            Record(Ok(())),
        ];
        assert_eq!(&trace[..reuse.len()], reuse);
        trace = &trace[reuse.len()..];
    }
    assert!(trace.is_empty());
    Ok(())
}

#[path = "common/shared.rs"]
mod shared;
