#![forbid(unsafe_code)]

use stm::{Backend, Error, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::explicit::loops::{Context, Layout, Stm, fill8, find8, stop, sum8};

fn once(result: Result<u32, Error>) -> Report<u32> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

#[test]
fn expansion_bounds() {
    assert_eq!((stop::K, stop::READ_BOUND, stop::WRITE_BOUND), (38, 0, 3));
    assert_eq!((sum8::K, sum8::READ_BOUND, sum8::WRITE_BOUND), (26, 8, 0));
    assert_eq!(
        (find8::K, find8::READ_BOUND, find8::WRITE_BOUND),
        (35, 8, 0)
    );
    assert_eq!(
        (fill8::K, fill8::READ_BOUND, fill8::WRITE_BOUND),
        (25, 0, 8)
    );
}

fn read_cases<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let initial = [4, 6, 8, 6, 9, 10, 11, 12];
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 8>(initial)).unwrap();
    let mut small = Context::<B, 3, 0>::new();
    for key in [9, 99] {
        let call = find8::bind(&db, db.values().slice::<8>(0)?, key)?;
        assert_eq!(call.run(&mut small, policy), once(Err(Error::ReadFull)));
        let next = find8::bind(&db, db.values().slice::<8>(0)?, 6)?;
        assert_eq!(next.run(&mut small, policy), once(Ok(1)));
    }
    let mut full = Context::<B, 8, 0>::new();
    for (key, k, expected) in [(4, 7, 0), (6, 11, 1), (12, 35, 7), (99, 35, 8)] {
        for (budget, result) in [(k - 1, Err(Error::Budget)), (k, Ok(expected))] {
            let call = find8::bind(&db, db.values().slice::<8>(0)?, key)?;
            assert_eq!(
                call.run(&mut full, policy.with_instruction_budget(budget)),
                once(result)
            );
        }
    }
    let call = sum8::bind(&db, db.values().slice::<8>(0)?)?;
    assert_eq!(call.run(&mut small, policy), once(Err(Error::ReadFull)));
    let next = find8::bind(&db, db.values().slice::<8>(0)?, 4)?;
    assert_eq!(next.run(&mut small, policy), once(Ok(0)));
    let short = sum8::bind(&db, db.values().slice::<8>(0)?)?;
    assert_eq!(
        short.run(&mut full, policy.with_instruction_budget(sum8::K - 1)),
        once(Err(Error::Budget))
    );
    let sum = sum8::bind(&db, db.values().slice::<8>(0)?)?;
    assert_eq!(
        sum.run(&mut full, policy.with_instruction_budget(sum8::K)),
        once(Ok(initial.iter().sum()))
    );
    assert_eq!(db.into_values(), initial);

    let initial = [0, 0, 0, u32::MAX, 1, 0, 0, 0];
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 8>(initial)).unwrap();
    let call = sum8::bind(&db, db.values().slice::<8>(0)?)?;
    assert_eq!(call.run(&mut full, policy), once(Err(Error::Arithmetic)));
    let next = find8::bind(&db, db.values().slice::<8>(0)?, 1)?;
    assert_eq!(next.run(&mut full, policy), once(Ok(4)));
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn rollback<B: Backend, const W: usize>(base: u32, budget: u32, error: Error) -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let initial = [41; 8];
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 8>(initial)).unwrap();
    let mut cx = Context::<B, 8, W>::new();
    let call = fill8::bind(&db, db.values().slice::<8>(0)?, base)?;
    assert_eq!(
        call.run(&mut cx, policy.with_instruction_budget(budget)),
        once(Err(error))
    );
    let next = sum8::bind(&db, db.values().slice::<8>(0)?)?;
    assert_eq!(next.run(&mut cx, policy), once(Ok(8 * 41)));
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn stop_cases<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 0, 3>::new();
    for (mode, result, expected) in [
        (0, Ok(1), [1, 2, 43]),
        (1, Err(Error::Aborted(7)), [41, 42, 43]),
        (2, Err(Error::WouldBlock), [41, 42, 43]),
        (3, Ok(3), [1, 2, 3]),
    ] {
        let db = Stm::<B>::with_layout(Layout::fixed::<u32, 6>([41, 42, 43, 44, 45, 46])).unwrap();
        let call = stop::bind(&db, db.values().slice::<3>(0)?, mode)?;
        assert_eq!(call.run(&mut cx, policy), once(result));
        // Reuse the same context without overwriting any evidence in the first array.
        let next = stop::bind(&db, db.values().slice::<3>(3)?, 3)?;
        assert_eq!(next.run(&mut cx, policy), once(Ok(3)));
        let [x, y, z] = expected;
        assert_eq!(db.into_values(), [x, y, z, 1, 2, 3]);
    }
    Ok(())
}

fn cases<B: Backend>() -> Result<(), Error> {
    stop_cases::<B>()?;
    read_cases::<B>()?;
    rollback::<B, 4>(0, fill8::K, Error::WriteFull)?;
    rollback::<B, 8>(u32::MAX - 3, 13, Error::Budget)?;
    rollback::<B, 8>(u32::MAX - 3, 14, Error::Arithmetic)?;
    rollback::<B, 8>(u32::MAX - 6, fill8::K, Error::Arithmetic)?;
    rollback::<B, 8>(0, fill8::K - 1, Error::Budget)?;
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 8>([0; 8])).unwrap();
    let mut cx = Context::<B, 0, 8>::new();
    let call = fill8::bind(&db, db.values().slice::<8>(0)?, u32::MAX - 7)?;
    assert_eq!(call.run(&mut cx, Policy::max_attempts(3)?), once(Ok(8)));
    assert_eq!(
        db.into_values(),
        core::array::from_fn(|i| u32::MAX - 7 + i as u32)
    );
    Ok(())
}

#[test]
fn early_exit_capacity_and_rollback() -> Result<(), Error> {
    cases::<GlobalLock>()?;
    cases::<Tl2>()?;
    cases::<Norec>()
}
