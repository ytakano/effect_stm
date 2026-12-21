#![forbid(unsafe_code)]

use stm::{Backend, Error, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::explicit::bits::{
    Context, Layout, Stm, after_write, bit_flip, guarded, test_and_set,
};

#[test]
fn constant_errors_are_lazy() -> Result<(), Error> {
    assert_eq!(
        (guarded::K, guarded::READ_BOUND, guarded::WRITE_BOUND),
        (12, 0, 0)
    );
    constants::<GlobalLock>()?;
    constants::<Tl2>()?;
    constants::<Norec>()
}

fn constants<B: Backend>() -> Result<(), Error> {
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 1>([42])).unwrap();
    let mut cx = Context::<B, 0, 0>::new();
    for op in 0..=5 {
        let call = guarded::bind(&db, op)?;
        let expected = if op == 5 {
            Ok(0)
        } else {
            Err(Error::Arithmetic)
        };
        assert_eq!(
            call.run(&mut cx, Policy::max_attempts(2)?),
            Report {
                result: expected,
                attempts: 1,
                conflicts: 0
            }
        );
    }
    assert_eq!(db.into_values(), [42]);
    Ok(())
}

fn boundaries<B: Backend>() -> Result<(), Error> {
    let mut cx = Context::<B, 1, 1>::new();
    let policy = Policy::max_attempts(3)?;
    for (op, a, b) in [
        (0, u32::MAX, 2),
        (1, 1, 0),
        (2, 0, 0),
        (7, 1, 32),
        (8, 0, 32),
        (7, 0, u32::MAX),
        (8, u32::MAX, u32::MAX),
    ] {
        // Each skipped case charges one comparison and one branch.
        let cost = 1 + op * 2 + 3;
        for (budget, error) in [
            (cost - 1, Error::Budget),
            (cost, Error::Arithmetic),
            (after_write::K, Error::Arithmetic),
        ] {
            let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([0x8000_0000, 7])).unwrap();

            let call = after_write::bind(&db, db.values().at(0)?, op, a, b)?;
            assert_eq!(
                call.run(&mut cx, policy.with_instruction_budget(budget)),
                Report {
                    result: Err(error),
                    attempts: 1,
                    conflicts: 0
                }
            );
            // Reuse the same context and observe the old word through a successful transaction.
            assert_eq!(
                bit_flip::bind(&db, db.values().at(0)?, 0)?
                    .run(&mut cx, policy)
                    .result,
                Ok(0)
            );
            assert_eq!(db.into_values(), [0x8000_0001, 7]);
        }
    }
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 1>([0])).unwrap();

    for bit in [32, u32::MAX] {
        let mut empty = Context::<B, 0, 0>::new();
        assert_eq!(
            test_and_set::bind(&db, db.values().at(0)?, bit)?
                .run(&mut empty, policy)
                .result,
            Err(Error::Arithmetic)
        );
        assert_eq!(
            bit_flip::bind(&db, db.values().at(0)?, bit)?
                .run(&mut empty, policy)
                .result,
            Err(Error::Arithmetic)
        );
    }
    for bit in [0, 31] {
        for expected in [0, 1] {
            assert_eq!(
                test_and_set::bind(&db, db.values().at(0)?, bit)?
                    .run(&mut cx, policy)
                    .result,
                Ok(expected)
            );
        }
        for expected in [1, 0] {
            assert_eq!(
                bit_flip::bind(&db, db.values().at(0)?, bit)?
                    .run(&mut cx, policy)
                    .result,
                Ok(expected)
            );
        }
    }
    assert_eq!(db.into_values(), [0x8000_0001]);
    Ok(())
}

#[test]
fn rollback_and_shift_boundaries() -> Result<(), Error> {
    assert_eq!(
        (
            test_and_set::K,
            test_and_set::READ_BOUND,
            test_and_set::WRITE_BOUND
        ),
        (7, 1, 1)
    );
    assert_eq!(
        (bit_flip::K, bit_flip::READ_BOUND, bit_flip::WRITE_BOUND),
        (7, 1, 1)
    );
    assert_eq!(
        (
            after_write::K,
            after_write::READ_BOUND,
            after_write::WRITE_BOUND
        ),
        (23, 0, 1)
    );
    boundaries::<GlobalLock>()?;
    boundaries::<Tl2>()?;
    boundaries::<Norec>()
}

fn flip_failure<B: Backend, const R: usize, const W: usize>(
    bit: u32,
    budget: u32,
    error: Error,
) -> Result<(), Error> {
    let initial = [0x8000_0001, 7];
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>(initial)).unwrap();
    let mut cx = Context::<B, R, W>::new();
    let policy = Policy::max_attempts(8)?;
    let call = bit_flip::bind(&db, db.values().at(0)?, bit)?;
    let single = |result| Report {
        result,
        attempts: 1,
        conflicts: 0,
    };
    assert_eq!(
        call.run(&mut cx, policy.with_instruction_budget(budget)),
        single(Err(error)),
        "{}",
        B::ID
    );
    if R > 0 && W > 0 {
        let next = bit_flip::bind(&db, db.values().at(0)?, 31)?;
        assert_eq!(next.run(&mut cx, policy), single(Ok(1)));
        assert_eq!(db.into_values(), [1, 7]);
    } else {
        // This transaction needs no log slots, even with zero capacity.
        assert_eq!(guarded::bind(&db, 5)?.run(&mut cx, policy), single(Ok(0)));
        assert_eq!(db.into_values(), initial);
    }
    Ok(())
}

fn flip_failures<B: Backend>() -> Result<(), Error> {
    flip_failure::<B, 0, 1>(31, 256, Error::ReadFull)?;
    flip_failure::<B, 1, 0>(31, 256, Error::WriteFull)?;
    flip_failure::<B, 1, 1>(32, 256, Error::Arithmetic)?;
    // The write has been logged when the final return runs out of budget.
    flip_failure::<B, 1, 1>(31, bit_flip::K - 1, Error::Budget)
}

#[test]
fn bit_flip_discards_writes_and_reuses_the_context_after_failure() -> Result<(), Error> {
    flip_failures::<GlobalLock>()?;
    flip_failures::<Tl2>()?;
    flip_failures::<Norec>()
}
