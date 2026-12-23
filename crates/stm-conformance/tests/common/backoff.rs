//! Exercise both generated retry loops with a backend that checks cleanup.
use super::{
    Context, Layout, Stm, constant, pair,
    probe::{Event::*, Probe, TRACE},
    update,
};
use stm::{
    ConflictReason::{Begin as Start, Validation, WriteLock},
    Error, Policy,
    spi::AttemptOutcome::{Aborted, Committed, Conflict},
};

#[test]
fn hooks_after_cleanup_include_final_conflict_and_skip_last_delay() -> Result<(), Error> {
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
            Record(Conflict(Start)),
            Backoff(Start, 1),
            Begin,
            Write(0, 41),
            WriteConflict(1, 42),
            Abort,
            Record(Conflict(WriteLock)),
            Backoff(WriteLock, 2),
            Begin,
            Write(0, 41),
            Write(1, 42),
            Read(0, 41),
            Commit,
            Record(Conflict(Validation)),
        ]
    );
    assert_eq!(cx.last_conflict_slot(), None);
    TRACE.set(Some(Vec::new()));
    let report = call()?.run(&mut cx, policy.with_instruction_budget(pair::K - 1));
    assert_eq!(report.result, Err(Error::Budget));
    assert!(
        !TRACE
            .take()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Record(_) | Backoff(..)))
    );
    assert_eq!(db.into_values(), [10, 20]);
    Ok(())
}

#[test]
fn single_destination_and_static_multi_write_bound_control_history() -> Result<(), Error> {
    type B = Probe<0, true, false, true>;
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([10, u32::MAX])).unwrap();
    let mut cx = Context::<B, 1, 1>::new();
    let p = Policy::max_attempts(3)?;
    let x = || db.values().at(0);
    let y = || db.values().at(1);
    TRACE.set(Some(Vec::new()));
    assert_eq!(constant::bind(&db)?.run(&mut cx, p).result, Ok(42));
    assert_eq!(
        update::bind(&db, x()?, x()?)?.run(&mut cx, p).result,
        Ok(11)
    );
    assert_eq!(
        update::bind(&db, y()?, y()?)?.run(&mut cx, p).result,
        Err(Error::Arithmetic)
    );
    // The two write arguments alias at run time.
    assert_eq!(pair::bind(&db, x()?, x()?)?.run(&mut cx, p).result, Ok(42));
    assert_eq!(
        TRACE.take().unwrap(),
        [
            Begin,
            Commit,
            Begin,
            Read(0, 10),
            Write(0, 11),
            Read(0, 11),
            Commit,
            Record(Committed),
            Begin,
            Read(1, u32::MAX),
            Abort,
            Record(Aborted),
            Begin,
            Write(0, 41),
            Write(0, 42),
            Read(0, 42),
            Commit,
            Record(Committed),
        ]
    );
    assert_eq!(db.into_values(), [42, u32::MAX]);
    Ok(())
}

stm::stm_module! {
    pub mod bank {
        pub shared { count:u32=10, other:u32=20, slots:[u32;2]=[0,0] }
        pub transaction add() -> u32 {
            let n=read(count)+1;
            write(count,n);
            n
        }
        pub transaction multi() -> u32 {
            write(count,11);
            write(other,21);
            11
        }
        pub transaction indirect(i:u32) -> u32 {
            let n=read(slots[i])+1;
            write(slots[i],n);
            n
        }
    }
}

#[test]
fn shared_updates_require_a_static_destination_or_multiple_writes_and_full_budget() {
    type B = Probe<1, true, false, true>;
    let db = bank::Stm::<B>::new().unwrap();
    let mut cx = bank::Context::<B>::new();
    let p = Policy::max_attempts(2)
        .unwrap()
        .with_instruction_budget(bank::add::K);
    let call = bank::add::bind(&db).unwrap();
    TRACE.set(Some(Vec::new()));
    assert_eq!(call.run(&mut cx, p).result, Ok(11));
    assert_eq!(
        TRACE.take().unwrap(),
        [
            Begin,
            Read(0, 10),
            Write(0, 11),
            Commit,
            Record(Conflict(Validation)),
            Backoff(Validation, 1),
            Begin,
            Read(0, 10),
            Write(0, 11),
            Commit,
            Record(Committed),
        ]
    );
    TRACE.set(Some(Vec::new()));
    assert_eq!(
        call.run(&mut cx, p.with_instruction_budget(bank::add::K - 1))
            .result,
        Err(stm::containers::Failure::Stm(stm::Fault::Budget))
    );
    let p = Policy::max_attempts(2).unwrap();
    assert_eq!(
        bank::indirect::bind(&db, 0).unwrap().run(&mut cx, p).result,
        Ok(1)
    );
    assert!(
        !TRACE
            .take()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Record(_) | Backoff(..)))
    );
    TRACE.set(Some(Vec::new()));
    assert_eq!(
        bank::multi::bind(&db).unwrap().run(&mut cx, p).result,
        Ok(11)
    );
    assert_eq!(TRACE.take().unwrap().last(), Some(&Record(Committed)));
    let values = db.into_values();
    assert_eq!((values.count, values.other, values.slots), (11, 21, [1, 0]));
}
