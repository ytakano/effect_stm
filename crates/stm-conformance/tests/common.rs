#![forbid(unsafe_code)]

mod probe;

use probe::{Event::*, Probe, TRACE};
use stm::{Backend, Error, Policy, Report, stm_module};
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};

stm_module! {
    pub mod ops {
        pub transaction constant() -> u32 { 42 }

        pub transaction observe(x: Var, y: Var) -> u32 {
            let first = read(x);
            let second = read(y);
            if first == second { return first; }
            abort(1);
        }

        pub transaction overwrite(x: Var, y: Var) -> u32 {
            write(x, 31);
            let first = read(y);
            write(y, 32);
            if first == 31 { return read(x); }
            abort(2);
        }

        pub transaction update(x: Var, y: Var) -> u32 {
            let old = read(x);
            write(x, old + 1);
            read(y)
        }

        pub transaction pair(x: Var, y: Var) -> u32 {
            write(x, 41);
            write(y, 42);
            read(x)
        }

        pub transaction stop(x: Var, mode: u32) -> u32 {
            write(x, 99);
            if mode == 0 { abort(7); }
            if mode == 1 { retry(); }
            if mode == 3 { return mode - 4; }
            read(x)
        }
    }
}

use ops::{Context, Stm, constant, observe, overwrite, pair, stop, update};

fn once(result: Result<u32, Error>) -> Report<u32> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

fn aliases<B: Backend>() -> Result<(), Error> {
    let db = Stm::<B, 1>::new([10]);
    let policy = Policy::max_attempts(3)?;
    let mut reads = Context::<B, 1, 0>::new();
    let mut writes = Context::<B, 0, 1>::new();
    let call = observe::bind(&db, db.tvar(0)?, db.tvar(0)?)?;
    assert_eq!(call.run(&mut reads, policy), once(Ok(10)));
    let call = overwrite::bind(&db, db.tvar(0)?, db.tvar(0)?)?;
    assert_eq!(call.run(&mut writes, policy), once(Ok(32)));
    assert_eq!(db.into_values(), [32]);
    Ok(())
}

#[test]
fn c02_aliases_repeat_shared_reads_and_overwrite_without_a_shared_read() -> Result<(), Error> {
    aliases::<GlobalLock>()?;
    aliases::<Tl2>()?;
    aliases::<Dctl>()?;
    aliases::<Dcotl>()?;
    aliases::<TwoPlsf>()?;
    aliases::<Multiverse>()?;
    aliases::<Norec>()
}

fn zero_capacity<B: Backend>() -> Result<(), Error> {
    let db = Stm::<B, 2>::new([10, 20]);
    let mut cx = Context::<B, 0, 0>::new();
    let policy = Policy::max_attempts(3)?;
    let read = observe::bind(&db, db.tvar(0)?, db.tvar(0)?)?;
    assert_eq!(read.run(&mut cx, policy), once(Err(Error::ReadFull)));
    assert_eq!(constant::bind(&db)?.run(&mut cx, policy), once(Ok(42)));
    let write = pair::bind(&db, db.tvar(0)?, db.tvar(1)?)?;
    assert_eq!(write.run(&mut cx, policy), once(Err(Error::WriteFull)));
    assert_eq!(constant::bind(&db)?.run(&mut cx, policy), once(Ok(42)));
    // A read entry does not grant write capacity, even for the same slot.
    let mut reads = Context::<B, 1, 0>::new();
    let call = update::bind(&db, db.tvar(0)?, db.tvar(0)?)?;
    assert_eq!(call.run(&mut reads, policy), once(Err(Error::WriteFull)));
    let next = observe::bind(&db, db.tvar(0)?, db.tvar(0)?)?;
    assert_eq!(next.run(&mut reads, policy), once(Ok(10)));
    assert_eq!(db.into_values(), [10, 20]);
    Ok(())
}

#[test]
fn c03_zero_capacity_distinguishes_reads_and_writes() -> Result<(), Error> {
    zero_capacity::<GlobalLock>()?;
    zero_capacity::<Tl2>()?;
    zero_capacity::<Dctl>()?;
    zero_capacity::<Dcotl>()?;
    zero_capacity::<TwoPlsf>()?;
    zero_capacity::<Multiverse>()?;
    zero_capacity::<Norec>()
}

fn full_logs<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 1, 1>::new();
    let db = Stm::<B, 2>::new([10, 20]);
    // Updating x must not free its read entry for a different shared read.
    let call = update::bind(&db, db.tvar(0)?, db.tvar(1)?)?;
    assert_eq!(call.run(&mut cx, policy), once(Err(Error::ReadFull)));
    let next = update::bind(&db, db.tvar(0)?, db.tvar(0)?)?;
    assert_eq!(next.run(&mut cx, policy), once(Ok(11)));
    assert_eq!(db.into_values(), [11, 20]);

    let db = Stm::<B, 2>::new([10, 20]);
    let call = pair::bind(&db, db.tvar(0)?, db.tvar(1)?)?;
    assert_eq!(call.run(&mut cx, policy), once(Err(Error::WriteFull)));
    // Reuse the write log for a different slot, leaving the failed write observable if leaked.
    let next = update::bind(&db, db.tvar(1)?, db.tvar(1)?)?;
    assert_eq!(next.run(&mut cx, policy), once(Ok(21)));
    assert_eq!(db.into_values(), [10, 21]);

    let db = Stm::<B, 2>::new([10, 20]);
    let overwrite = pair::bind(&db, db.tvar(0)?, db.tvar(0)?)?;
    assert_eq!(overwrite.run(&mut cx, policy), once(Ok(42)));
    assert_eq!(db.into_values(), [42, 20]);
    Ok(())
}

#[test]
fn c03_full_logs_reject_only_new_slots_and_allow_immediate_reuse() -> Result<(), Error> {
    full_logs::<GlobalLock>()?;
    full_logs::<Tl2>()?;
    full_logs::<Dctl>()?;
    full_logs::<Dcotl>()?;
    full_logs::<TwoPlsf>()?;
    full_logs::<Multiverse>()?;
    full_logs::<Norec>()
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
        let db = Stm::<B, 1>::new([10]);
        let call = stop::bind(&db, db.tvar(0)?, mode)?;
        assert_eq!(
            call.run(&mut cx, policy.with_instruction_budget(budget)),
            once(Err(error))
        );
        let next = update::bind(&db, db.tvar(0)?, db.tvar(0)?)?;
        assert_eq!(next.run(&mut cx, policy), once(Ok(11)));
        assert_eq!(db.into_values(), [11]);
    }
    Ok(())
}

#[test]
fn c08_abort_would_block_and_budget_discard_writes_without_retry() -> Result<(), Error> {
    nonconflicts::<GlobalLock>()?;
    nonconflicts::<Tl2>()?;
    nonconflicts::<Dctl>()?;
    nonconflicts::<Dcotl>()?;
    nonconflicts::<TwoPlsf>()?;
    nonconflicts::<Multiverse>()?;
    nonconflicts::<Norec>()
}

#[test]
fn c08_abort_is_explicit_and_budget_stops_before_the_next_operation() -> Result<(), Error> {
    TRACE.set(Some(Vec::with_capacity(45)));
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
        let reuse = [Begin, Read(0, 10), Write(0, 11), Read(0, 11), Commit];
        assert_eq!(&trace[..reuse.len()], reuse);
        trace = &trace[reuse.len()..];
    }
    assert!(trace.is_empty());
    Ok(())
}
