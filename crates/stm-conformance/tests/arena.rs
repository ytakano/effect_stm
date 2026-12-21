#![forbid(unsafe_code)]

#[path = "support/fixture.rs"]
mod fixture;
use fixture::{Fixture, from_snapshot};
use stm::{Backend, Error, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::nodes::{
    Context, ListNode, Stm, TreeNode, child, contains8, edit, pop_front, swap_front,
};

fn once(result: Result<u32, Error>) -> Report<u32> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

#[test]
fn shapes_ownership_and_static_bounds() -> Result<(), Error> {
    type Db = Stm<GlobalLock, 65>;
    let db = Db::with_typed_arena::<32, ListNode>(0)?;
    let other = Db::with_typed_arena::<32, ListNode>(0)?;
    Db::with_typed_arena::<3, TreeNode>(55)?;
    for error in [
        Db::with_typed_arena::<32, ListNode>(1).err(),
        Db::with_typed_arena::<3, TreeNode>(56).err(),
        Db::with_typed_arena::<1, TreeNode>(usize::MAX - 1).err(),
        Db::with_typed_arena::<0, TreeNode>(0).err(),
        Db::with_typed_arena::<{ u32::MAX }, TreeNode>(0).err(),
        db.tvar(1).err(),
        db.arena::<1>(0).err(),
    ] {
        assert_eq!(error, Some(Error::OutOfBounds));
    }
    assert_eq!(
        pop_front::bind(&db, other.typed_arena()?).err(),
        Some(Error::ForeignStore)
    );
    for slot in [0, 2, 64] {
        let mut image = [0; 65];
        image[slot] = 33;
        assert_eq!(
            Db::with_typed_arena_initial::<32, ListNode>(0, image).err(),
            Some(Error::OutOfBounds)
        );
    }
    macro_rules! bounds {
        ($tx:ident,$k:literal,$r:literal,$w:literal) => {
            assert_eq!(($tx::K, $tx::READ_BOUND, $tx::WRITE_BOUND), ($k, $r, $w));
        };
    }
    bounds!(contains8, 69, 17, 0);
    bounds!(pop_front, 14, 3, 2);
    bounds!(swap_front, 19, 3, 3);
    bounds!(child, 10, 4, 0);
    bounds!(edit, 37, 3, 6);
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
    let mut full = Context::<Fixture<B>, 17, 0>::new();
    let mut small = Context::<Fixture<B>, 16, 0>::new();
    for (n, last, expected) in [
        (8, 0, Ok(0)),
        (9, 9, Err(Error::Aborted(3))),
        (8, 1, Err(Error::Aborted(3))),
        (8, 33, Err(Error::OutOfBounds)),
        (8, u32::MAX, Err(Error::OutOfBounds)),
    ] {
        let mut initial = chain(n);
        initial[16] = last;
        let db = from_snapshot(initial, || {
            Stm::<Fixture<B>, 65>::with_typed_arena::<32, ListNode>(0)
        })?;
        let find = |key| contains8::bind(&db, db.typed_arena()?, key);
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
    let db = from_snapshot(initial, || {
        Stm::<Fixture<B>, 65>::with_typed_arena::<32, ListNode>(0)
    })?;
    let mut tiny = Context::<Fixture<B>, 3, 0>::new();
    let call = contains8::bind(&db, db.typed_arena()?, 0)?;
    assert_eq!(call.run(&mut tiny, policy), once(Err(Error::Aborted(3))));
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn rollback<B: Backend, const W: usize>(budget: u32, error: Error) -> Result<(), Error> {
    let initial = chain(3);
    let db = Stm::<B, 65>::with_typed_arena_initial::<32, ListNode>(0, initial)?;
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 17, W>::new();
    let call = pop_front::bind(&db, db.typed_arena()?)?;
    assert_eq!(
        call.run(&mut cx, policy.with_instruction_budget(budget)),
        once(Err(error))
    );
    let check = contains8::bind(&db, db.typed_arena()?, 100)?;
    assert_eq!(check.run(&mut cx, policy), once(Ok(1)));
    let swap = swap_front::bind(&db, db.typed_arena()?)?;
    assert_eq!(
        swap.run(
            &mut cx,
            policy.with_instruction_budget(budget + swap_front::K - pop_front::K)
        ),
        once(Err(error))
    );
    let check = contains8::bind(&db, db.typed_arena()?, 102)?;
    assert_eq!(check.run(&mut cx, policy), once(Ok(1)));
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn updates<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<Fixture<B>, 17, 3>::new();
    for (root, link, error) in [
        (0, 0, Error::WouldBlock),
        (33, 0, Error::OutOfBounds),
        (1, 33, Error::OutOfBounds),
    ] {
        let mut initial = chain(1);
        initial[0] = root;
        initial[2] = link;
        let db = from_snapshot(initial, || {
            Stm::<Fixture<B>, 65>::with_typed_arena::<32, ListNode>(0)
        })?;
        assert_eq!(
            pop_front::bind(&db, db.typed_arena()?)?.run(&mut cx, policy),
            once(Err(error))
        );
        assert_eq!(
            swap_front::bind(&db, db.typed_arena()?)?.run(&mut cx, policy),
            once(Err(error))
        );
        assert_eq!(db.into_values(), initial);
    }
    for link in [0, 1] {
        let mut initial = chain(1);
        initial[2] = link;
        let db = from_snapshot(initial, || {
            Stm::<Fixture<B>, 65>::with_typed_arena::<32, ListNode>(0)
        })?;
        assert_eq!(
            swap_front::bind(&db, db.typed_arena()?)?.run(&mut cx, policy),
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
    let db = from_snapshot(last, || {
        Stm::<Fixture<B>, 65>::with_typed_arena::<32, ListNode>(0)
    })?;
    assert_eq!(
        pop_front::bind(&db, db.typed_arena()?)?.run(&mut cx, policy),
        once(Ok(u32::MAX))
    );
    last[0] = 1;
    last[64] = 0;
    assert_eq!(db.into_values(), last);
    let db = from_snapshot(chain(3), || {
        Stm::<Fixture<B>, 65>::with_typed_arena::<32, ListNode>(0)
    })?;
    assert_eq!(
        swap_front::bind(&db, db.typed_arena()?)?.run(&mut cx, policy),
        once(Ok(1))
    );
    let mut expected = chain(3);
    expected[0] = 2;
    expected[2] = 3;
    expected[4] = 1;
    assert_eq!(db.into_values(), expected);
    let db = from_snapshot(expected, || {
        Stm::<Fixture<B>, 65>::with_typed_arena::<32, ListNode>(0)
    })?;
    assert_eq!(
        pop_front::bind(&db, db.typed_arena()?)?.run(&mut cx, policy),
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
    let db = from_snapshot(initial, || {
        Stm::<Fixture<B>, 12>::with_typed_arena::<3, TreeNode>(1)
    })?;
    let mut cx = Context::<Fixture<B>, 2, 0>::new();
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
        let call = child::bind(&db, db.typed_arena()?, index, side)?;
        assert_eq!(call.run(&mut cx, policy), once(result));
    }
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn pending_link<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    // Both the link and the destination value come from the pending write log.
    let mut cx = Context::<B, 1, 3>::new();
    for (code, result) in [(0, 0), (3, 40)] {
        let mut expected = [2, 40, 0, 2, 50, 0, 0, 60, 0, 0];
        let db = Stm::<B, 10>::with_typed_arena_initial::<3, TreeNode>(0, expected)?;
        assert_eq!(db.tvar(3).err(), Some(Error::OutOfBounds));
        let bad = edit::bind(&db, db.typed_arena()?, 2, 0, 4)?;
        assert_eq!(bad.run(&mut cx, policy), once(Err(Error::OutOfBounds)));
        assert_eq!(db.into_values(), expected);
        let db = Stm::<B, 10>::with_typed_arena_initial::<3, TreeNode>(0, expected)?;
        let good = edit::bind(&db, db.typed_arena()?, 2, 0, code)?;
        assert_eq!(good.run(&mut cx, policy), once(Ok(result)));
        expected[0] = 1;
        expected[3] = code;
        if code == 3 {
            expected[7] = 40;
        }
        assert_eq!(db.into_values(), expected);
    }
    Ok(())
}

fn read_capacity<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut initial = [0; 75];
    initial[..10].copy_from_slice(&[3, 11, 3, 2, 22, 0, 0, 33, 0, 0]);
    let db = Stm::<B, 75>::with_typed_arena_initial::<3, TreeNode>(0, initial)?;
    let mut small = Context::<B, 1, 3>::new();
    let list = Stm::<B, 75>::with_typed_arena::<32, ListNode>(10)?;
    let empty = || contains8::bind(&list, list.typed_arena()?, 11);
    for side in [0, 1] {
        // The valid link uses the only read entry before the child value.
        let valid = child::bind(&db, db.typed_arena()?, 0, side)?;
        assert_eq!(valid.run(&mut small, policy), once(Err(Error::ReadFull)));
        let invalid = child::bind(&db, db.typed_arena()?, 1, 1)?;
        assert_eq!(
            invalid.run(&mut small, policy),
            once(Err(Error::OutOfBounds))
        );
        assert_eq!(empty()?.run(&mut small, policy), once(Ok(0)));
    }
    // Updating the left link leaves the right link and source value as distinct reads.
    let copy = edit::bind(&db, db.typed_arena()?, 1, 0, 0)?;
    assert_eq!(copy.run(&mut small, policy), once(Err(Error::ReadFull)));
    assert_eq!(empty()?.run(&mut small, policy), once(Ok(0)));
    assert_eq!(db.into_values(), initial);

    let db = Stm::<B, 75>::with_typed_arena_initial::<3, TreeNode>(0, initial)?;
    let mut full = Context::<B, 2, 3>::new();
    let copy = edit::bind(&db, db.typed_arena()?, 1, 0, 0)?;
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
    pending_link::<B>()?;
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

#[test]
fn initial_image_checks_nested_flags_and_links_in_every_node() -> Result<(), Error> {
    use stm_workloads::samples::{PacketNode, Stm};
    type Db = Stm<GlobalLock, 21>;
    let mut cells = [0; 21];
    cells[0] = u32::MAX;
    cells[1] = 2;
    cells[2] = 1;
    cells[3] = u32::MAX;
    cells[10] = 2;
    cells[11] = 1;
    cells[16] = 1;
    cells[19] = 1;
    cells[20] = u32::MAX;
    for slot in [2, 7, 10, 11, 16, 19] {
        let mut malformed = cells;
        malformed[slot] = if matches!(slot, 10 | 19) { 3 } else { 2 };
        assert_eq!(
            Db::with_typed_arena_initial::<2, PacketNode>(1, malformed).err(),
            Some(Error::OutOfBounds)
        );
    }
    let db = Db::with_typed_arena_initial::<2, PacketNode>(1, cells)?;
    assert_eq!(db.into_values(), cells);
    Ok(())
}
