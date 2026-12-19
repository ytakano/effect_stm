#![forbid(unsafe_code)]

use stm::{Backend, Error, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::nodes::{Context, Stm, child, contains8, edit, pop_front, swap_front};

fn once(result: Result<u32, Error>) -> Report<u32> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

#[test]
fn shapes_ownership_and_static_bounds() -> Result<(), Error> {
    let db = Stm::<GlobalLock, 65>::new([0; 65]);
    let other = Stm::<GlobalLock, 65>::new([0; 65]);
    let _ = db.arena::<32, 1>(0)?;
    let _ = db.arena::<3, 2>(55)?;
    for error in [
        db.arena::<32, 1>(1).err(),
        db.arena::<3, 2>(56).err(),
        db.arena::<1, 1>(usize::MAX - 1).err(),
        db.arena::<0, 2>(0).err(),
        db.arena::<1, 0>(0).err(),
        db.arena::<1, 3>(0).err(),
        db.arena::<{ u32::MAX }, 2>(0).err(),
        db.arena::<1, { u32::MAX }>(0).err(),
    ] {
        assert_eq!(error, Some(Error::OutOfBounds));
    }
    assert_eq!(
        pop_front::bind(&db, other.arena::<32, 1>(0)?).err(),
        Some(Error::ForeignStore)
    );
    macro_rules! bounds {
        ($tx:ident,$k:literal,$r:literal,$w:literal) => {
            assert_eq!(($tx::K, $tx::READ_BOUND, $tx::WRITE_BOUND), ($k, $r, $w));
        };
    }
    bounds!(contains8, 69, 17, 0);
    bounds!(pop_front, 14, 3, 2);
    bounds!(swap_front, 19, 3, 3);
    bounds!(child, 10, 4, 0);
    bounds!(edit, 16, 3, 3);
    Ok(())
}

fn chain(n: usize) -> [u32; 65] {
    let mut data = [0; 65];
    if n != 0 {
        data[0] = 1;
    }
    for i in 0..n {
        data[1 + 2 * i] = 100 + i as u32;
        if i + 1 < n {
            data[2 + 2 * i] = i as u32 + 2;
        }
    }
    data
}

fn search<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut full = Context::<B, 17, 0>::new();
    let mut small = Context::<B, 16, 0>::new();
    for (n, last, expected) in [
        (8, 0, Ok(0)),
        (9, 9, Err(Error::Aborted(3))),
        (8, 1, Err(Error::Aborted(3))),
        (8, 33, Err(Error::OutOfBounds)),
        (8, u32::MAX, Err(Error::OutOfBounds)),
    ] {
        let mut initial = chain(n);
        initial[16] = last;
        let db = Stm::<B, 65>::new(initial);
        let find = |key| contains8::bind(&db, db.arena::<32, 1>(0)?, key);
        assert_eq!(
            find(108)?.run(&mut small, policy),
            once(Err(Error::ReadFull))
        );
        assert_eq!(find(107)?.run(&mut small, policy), once(Ok(1)));
        assert_eq!(find(108)?.run(&mut full, policy), once(expected));
        assert_eq!(find(100)?.run(&mut full, policy), once(Ok(1)));
        assert_eq!(db.into_values(), initial);
    }
    let mut initial = chain(1);
    initial[2] = 1;
    let db = Stm::<B, 65>::new(initial);
    let mut tiny = Context::<B, 3, 0>::new();
    let call = contains8::bind(&db, db.arena::<32, 1>(0)?, 0)?;
    assert_eq!(call.run(&mut tiny, policy), once(Err(Error::Aborted(3))));
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn rollback<B: Backend, const W: usize>(budget: u32, error: Error) -> Result<(), Error> {
    let initial = chain(3);
    let db = Stm::<B, 65>::new(initial);
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 17, W>::new();
    let call = pop_front::bind(&db, db.arena::<32, 1>(0)?)?;
    assert_eq!(
        call.run(&mut cx, policy.with_instruction_budget(budget)),
        once(Err(error))
    );
    let check = contains8::bind(&db, db.arena::<32, 1>(0)?, 100)?;
    assert_eq!(check.run(&mut cx, policy), once(Ok(1)));
    let swap = swap_front::bind(&db, db.arena::<32, 1>(0)?)?;
    assert_eq!(
        swap.run(
            &mut cx,
            policy.with_instruction_budget(budget + swap_front::K - pop_front::K)
        ),
        once(Err(error))
    );
    let check = contains8::bind(&db, db.arena::<32, 1>(0)?, 102)?;
    assert_eq!(check.run(&mut cx, policy), once(Ok(1)));
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn updates<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 17, 3>::new();
    for (root, link, error) in [
        (0, 0, Error::WouldBlock),
        (33, 0, Error::OutOfBounds),
        (1, 33, Error::OutOfBounds),
    ] {
        let mut initial = chain(1);
        initial[0] = root;
        initial[2] = link;
        let db = Stm::<B, 65>::new(initial);
        assert_eq!(
            pop_front::bind(&db, db.arena::<32, 1>(0)?)?.run(&mut cx, policy),
            once(Err(error))
        );
        assert_eq!(
            swap_front::bind(&db, db.arena::<32, 1>(0)?)?.run(&mut cx, policy),
            once(Err(error))
        );
        assert_eq!(db.into_values(), initial);
    }
    for link in [0, 1] {
        let mut initial = chain(1);
        initial[2] = link;
        let db = Stm::<B, 65>::new(initial);
        assert_eq!(
            swap_front::bind(&db, db.arena::<32, 1>(0)?)?.run(&mut cx, policy),
            once(Err(Error::WouldBlock))
        );
        assert_eq!(db.into_values(), initial);
    }
    rollback::<B, 1>(pop_front::K, Error::WriteFull)?;
    rollback::<B, 3>(pop_front::K - 1, Error::Budget)?;
    let mut last = [0; 65];
    last[0] = 32;
    last[63] = u32::MAX;
    last[64] = 1;
    let db = Stm::<B, 65>::new(last);
    assert_eq!(
        pop_front::bind(&db, db.arena::<32, 1>(0)?)?.run(&mut cx, policy),
        once(Ok(u32::MAX))
    );
    last[0] = 1;
    last[64] = 0;
    assert_eq!(db.into_values(), last);
    let db = Stm::<B, 65>::new(chain(3));
    assert_eq!(
        swap_front::bind(&db, db.arena::<32, 1>(0)?)?.run(&mut cx, policy),
        once(Ok(1))
    );
    let mut expected = chain(3);
    expected[0] = 2;
    expected[2] = 3;
    expected[4] = 1;
    assert_eq!(db.into_values(), expected);
    let db = Stm::<B, 65>::new(expected);
    assert_eq!(
        pop_front::bind(&db, db.arena::<32, 1>(0)?)?.run(&mut cx, policy),
        once(Ok(101))
    );
    expected[0] = 1;
    expected[4] = 0;
    assert_eq!(db.into_values(), expected);
    Ok(())
}

fn tree<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let initial = [77, 1, 10, 2, 3, 20, 0, 4, 30, 1, 0, 88];
    let db = Stm::<B, 12>::new(initial);
    let mut cx = Context::<B, 2, 0>::new();
    for (index, side, result) in [
        (0, 0, Ok(20)),
        (0, 1, Ok(30)),
        (0, u32::MAX, Ok(30)),
        (2, 0, Ok(10)),
        (2, 1, Err(Error::OutOfBounds)),
        (1, 1, Err(Error::OutOfBounds)),
        (3, 1, Err(Error::OutOfBounds)),
        (u32::MAX, 0, Err(Error::OutOfBounds)),
        (0, 0, Ok(20)),
    ] {
        let call = child::bind(&db, db.arena::<3, 2>(1)?, index, side)?;
        assert_eq!(call.run(&mut cx, policy), once(result));
    }
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn aliased_link<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    // Both the link and the destination value come from the pending write log.
    let mut cx = Context::<B, 1, 3>::new();
    for (code, result) in [(0, 0), (3, 40)] {
        let mut expected = [
            2, 40, 0, 2, 50, 0, 0, 60, 0, 0, 2, 40, 0, 2, 50, 0, 0, 60, 0, 0,
        ];
        let db = Stm::<B, 20>::new(expected);
        let bad = edit::bind(&db, db.arena::<3, 2>(0)?, db.tvar(3)?, 0, 4)?;
        assert_eq!(bad.run(&mut cx, policy), once(Err(Error::OutOfBounds)));
        // Reuse the context on a disjoint arena so a leaked root or link stays visible.
        let good = edit::bind(&db, db.arena::<3, 2>(10)?, db.tvar(13)?, 0, code)?;
        assert_eq!(good.run(&mut cx, policy), once(Ok(result)));
        expected[10] = 1;
        expected[13] = code;
        if code == 3 {
            expected[17] = 40;
        }
        assert_eq!(db.into_values(), expected);
    }
    Ok(())
}

fn read_capacity<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut initial = [0; 75];
    initial[..10].copy_from_slice(&[3, 11, 3, 2, 22, 0, 4, 33, 0, 0]);
    let db = Stm::<B, 75>::new(initial);
    let mut small = Context::<B, 1, 3>::new();
    let empty = || contains8::bind(&db, db.arena::<32, 1>(10)?, 11);
    for side in [0, 1] {
        // The valid link uses the only read entry before the child value.
        let valid = child::bind(&db, db.arena::<3, 2>(0)?, 0, side)?;
        assert_eq!(valid.run(&mut small, policy), once(Err(Error::ReadFull)));
        let invalid = child::bind(&db, db.arena::<3, 2>(0)?, 1, 1)?;
        assert_eq!(
            invalid.run(&mut small, policy),
            once(Err(Error::OutOfBounds))
        );
        assert_eq!(empty()?.run(&mut small, policy), once(Ok(0)));
    }
    // Updating the left link leaves the right link and source value as distinct reads.
    let copy = edit::bind(&db, db.arena::<3, 2>(0)?, db.tvar(2)?, 0, 0)?;
    assert_eq!(copy.run(&mut small, policy), once(Err(Error::ReadFull)));
    assert_eq!(empty()?.run(&mut small, policy), once(Ok(0)));
    assert_eq!(db.into_values(), initial);

    let db = Stm::<B, 75>::new(initial);
    let mut full = Context::<B, 2, 3>::new();
    let copy = edit::bind(&db, db.arena::<3, 2>(0)?, db.tvar(2)?, 0, 0)?;
    assert_eq!(copy.run(&mut full, policy), once(Ok(11)));
    let mut expected = initial;
    expected[0] = 1;
    expected[2] = 0;
    expected[4] = 11;
    assert_eq!(db.into_values(), expected);
    Ok(())
}

fn cases<B: Backend>() -> Result<(), Error> {
    read_capacity::<B>()?;
    aliased_link::<B>()?;
    search::<B>()?;
    updates::<B>()?;
    tree::<B>()
}

#[test]
fn typed_links_search_limits_and_rollback() -> Result<(), Error> {
    cases::<GlobalLock>()?;
    cases::<Tl2>()?;
    cases::<Norec>()
}
