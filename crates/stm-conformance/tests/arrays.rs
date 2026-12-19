#![forbid(unsafe_code)]

use stm::{Backend, Error, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::ring::{Context, Stm, alias, copy_at, dequeue, dequeue3, enqueue, enqueue3};

fn once(result: Result<u32, Error>) -> Report<u32> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

#[test]
fn typed_handles_and_static_bounds() -> Result<(), Error> {
    let db = Stm::<GlobalLock, 5>::new([0; 5]);
    let foreign = Stm::<GlobalLock, 5>::new([0; 5]);
    let _ = db.array::<5>(0)?;
    let _ = db.array::<3>(2)?;
    for error in [
        db.array::<0>(0).err(),
        db.array::<1>(5).err(),
        db.array::<3>(3).err(),
        db.array::<3>(usize::MAX - 1).err(),
        db.array::<{ u32::MAX }>(1).err(),
    ] {
        assert_eq!(error, Some(Error::OutOfBounds));
    }
    assert_eq!(
        copy_at::bind(&db, foreign.array::<3>(0)?, db.tvar(3)?, db.tvar(4)?).err(),
        Some(Error::ForeignStore)
    );
    assert_eq!(
        alias::bind(
            &db,
            db.array::<3>(0)?,
            foreign.array::<3>(0)?,
            db.tvar(0)?,
            0
        )
        .err(),
        Some(Error::ForeignStore)
    );
    macro_rules! bounds {
        ($tx:ident,$k:literal,$r:literal,$w:literal) => {
            assert_eq!(($tx::K, $tx::READ_BOUND, $tx::WRITE_BOUND), ($k, $r, $w));
        };
    }
    bounds!(enqueue, 16, 2, 2);
    bounds!(dequeue, 16, 3, 1);
    bounds!(enqueue3, 16, 2, 2);
    bounds!(dequeue3, 16, 3, 1);
    bounds!(copy_at, 8, 3, 1);
    bounds!(alias, 10, 2, 2);
    Ok(())
}

fn dynamic<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    // The source would exhaust this read log if evaluated before Resolve.
    let mut small = Context::<B, 1, 1>::new();
    for (i, error) in [
        (3, Error::OutOfBounds),
        (u32::MAX, Error::OutOfBounds),
        (2, Error::ReadFull),
    ] {
        let initial = [i, 0, 12, 13, 14];
        let db = Stm::<B, 5>::new(initial);
        let call = copy_at::bind(&db, db.array::<3>(1)?, db.tvar(0)?, db.tvar(4)?)?;
        assert_eq!(call.run(&mut small, policy), once(Err(error)));
        let next = copy_at::bind(&db, db.array::<3>(1)?, db.tvar(1)?, db.tvar(1)?)?;
        assert_eq!(next.run(&mut small, policy), once(Ok(0)));
        assert_eq!(db.into_values(), initial);
    }
    let mut cx = Context::<B, 2, 1>::new();
    for i in [0, 2] {
        let db = Stm::<B, 5>::new([i, 11, 12, 13, 17]);
        let call = copy_at::bind(&db, db.array::<3>(1)?, db.tvar(0)?, db.tvar(4)?)?;
        assert_eq!(call.run(&mut cx, policy), once(Ok(17)));
        let mut expected = [i, 11, 12, 13, 17];
        expected[1 + i as usize] = 17;
        assert_eq!(db.into_values(), expected);
    }

    // Writing over the index changes its next resolution within this attempt.
    let db = Stm::<B, 4>::new([0, 1, 2, 3]);
    let call = copy_at::bind(&db, db.array::<3>(0)?, db.tvar(0)?, db.tvar(3)?)?;
    assert_eq!(call.run(&mut cx, policy), once(Err(Error::OutOfBounds)));
    let next = copy_at::bind(&db, db.array::<3>(0)?, db.tvar(0)?, db.tvar(0)?)?;
    assert_eq!(next.run(&mut cx, policy), once(Ok(0)));
    assert_eq!(db.into_values(), [0, 1, 2, 3]);

    // The new index points at a third distinct shared read, after a pending write.
    let initial = [0, 11, 22, 1];
    let db = Stm::<B, 4>::new(initial);
    let call = copy_at::bind(&db, db.array::<3>(0)?, db.tvar(0)?, db.tvar(3)?)?;
    assert_eq!(call.run(&mut cx, policy), once(Err(Error::ReadFull)));
    let next = copy_at::bind(&db, db.array::<3>(0)?, db.tvar(0)?, db.tvar(0)?)?;
    assert_eq!(next.run(&mut cx, policy), once(Ok(0)));
    assert_eq!(db.into_values(), initial);

    let db = Stm::<B, 4>::new(initial);
    let mut full = Context::<B, 3, 1>::new();
    let call = copy_at::bind(&db, db.array::<3>(0)?, db.tvar(0)?, db.tvar(3)?)?;
    assert_eq!(call.run(&mut full, policy), once(Ok(11)));
    assert_eq!(db.into_values(), [1, 11, 22, 1]);

    // Overlap of two arrays and a single cell needs only one absolute write slot.
    let db = Stm::<B, 5>::new([10, 20, 30, 40, 50]);
    let mut tiny = Context::<B, 0, 1>::new();
    // Abort with a buffered write at slot 1. Later successful calls touch slot 2 only.
    let call = alias::bind(&db, db.array::<3>(0)?, db.array::<3>(1)?, db.tvar(4)?, 1)?;
    assert_eq!(
        call.run(&mut tiny, policy.with_instruction_budget(9)),
        once(Err(Error::Budget))
    );
    for (i, single, result) in [
        (2, 2, Ok(108)),
        (0, 0, Err(Error::WriteFull)),
        (2, 4, Ok(8)),
    ] {
        let call = alias::bind(
            &db,
            db.array::<3>(0)?,
            db.array::<3>(2)?,
            db.tvar(single)?,
            i,
        )?;
        assert_eq!(call.run(&mut tiny, policy), once(result));
    }
    assert_eq!(db.into_values(), [10, 20, 8, 40, 50]);
    Ok(())
}

fn fifo<B: Backend>() -> Result<(), Error> {
    let db = Stm::<B, 258>::new([0; 258]);
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 3, 2>::new();
    let push = |x| enqueue::bind(&db, db.array::<256>(0)?, db.tvar(256)?, db.tvar(257)?, x);
    let pop = || dequeue::bind(&db, db.array::<256>(0)?, db.tvar(256)?, db.tvar(257)?);
    for round in 0..2 {
        assert_eq!(pop()?.run(&mut cx, policy), once(Err(Error::WouldBlock)));
        for i in 0..255 {
            let value = round * 255 + i;
            assert_eq!(push(value)?.run(&mut cx, policy), once(Ok(value % 256)));
        }
        assert_eq!(
            push(999)?.run(&mut cx, policy),
            once(Err(Error::WouldBlock))
        );
        for i in 0..255 {
            assert_eq!(pop()?.run(&mut cx, policy), once(Ok(round * 255 + i)));
        }
    }
    assert_eq!(&db.into_values()[256..], &[254, 254]);

    for (h, t) in [(3, 0), (0, u32::MAX)] {
        let initial = [11, 12, 13, h, t];
        let db = Stm::<B, 5>::new(initial);
        let push = enqueue3::bind(&db, db.array::<3>(0)?, db.tvar(3)?, db.tvar(4)?, 42)?;
        let pop = dequeue3::bind(&db, db.array::<3>(0)?, db.tvar(3)?, db.tvar(4)?)?;
        assert_eq!(push.run(&mut cx, policy), once(Err(Error::Aborted(1))));
        assert_eq!(pop.run(&mut cx, policy), once(Err(Error::Aborted(1))));
        assert_eq!(db.into_values(), initial);
    }
    Ok(())
}

#[test]
fn array_boundaries_and_aliases() -> Result<(), Error> {
    dynamic::<GlobalLock>()?;
    dynamic::<Tl2>()?;
    dynamic::<Norec>()
}

#[test]
fn queue_wraparound_and_invalid_positions() -> Result<(), Error> {
    fifo::<GlobalLock>()?;
    fifo::<Tl2>()?;
    fifo::<Norec>()
}
