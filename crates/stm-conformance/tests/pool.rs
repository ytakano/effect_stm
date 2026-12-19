#![forbid(unsafe_code)]

use stm::{Backend, Error, FreeList, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::pools::{Context, Stm, cycle, peek, put, take};

use stm_workloads::layout;

#[test]
fn shape_arithmetic_and_free_list_initialization() -> Result<(), Error> {
    type Db = Stm<GlobalLock, 15>;
    for error in [
        Db::with_pool::<0, 1, FreeList>(0).err(),
        Db::with_pool::<1, 0, FreeList>(0).err(),
        Db::with_pool::<1, 3, FreeList>(0).err(),
        Db::with_pool::<1, { u32::MAX }, FreeList>(0).err(),
        Db::with_pool::<{ u32::MAX }, 1, FreeList>(0).err(),
        Db::with_pool::<0x7fff_ffff, 2, FreeList>(0).err(),
        Db::with_pool::<1, 1, FreeList>(usize::MAX).err(),
        Db::with_pool::<1, 1, FreeList>(usize::MAX - 5).err(),
        Db::with_pool::<4, 1, FreeList>(1).err(),
    ] {
        assert_eq!(error, Some(Error::OutOfBounds));
    }
    let db = Db::with_pool::<4, 1, FreeList>(0)?;
    let _ = db.pool_for_worker(usize::MAX)?;
    assert_eq!(
        db.into_values(),
        [0, 0, 0, 0, 2, 0, 0, 3, 0, 0, 4, 0, 0, 0, 1]
    );
    let db = Stm::<GlobalLock, 771>::with_pool::<256, 1, FreeList>(0)?;
    let cells = db.into_values();
    assert_eq!(cells[770], 1);
    assert_eq!(cells[766], 256);
    assert_eq!(cells[769], 0);
    Ok(())
}

fn mixed<B: Backend>() -> Result<(), Error> {
    // The pool owns [3,14), including both endpoints and the private head.
    let db = layout::Stm::<B, 17>::with_pool::<2, 2, FreeList>(3)?;
    let other = layout::Stm::<B, 17>::with_pool::<2, 2, FreeList>(0)?;
    for slot in 3..14 {
        assert_eq!(db.tvar(slot).err(), Some(Error::OutOfBounds));
        assert_eq!(db.array::<1>(slot).err(), Some(Error::OutOfBounds));
        assert_eq!(db.arena::<1, 1>(slot).err(), Some(Error::OutOfBounds));
    }
    assert_eq!(db.array::<17>(0).err(), Some(Error::OutOfBounds));
    assert_eq!(db.array::<2>(2).err(), Some(Error::OutOfBounds));
    assert_eq!(db.arena::<1, 1>(1).err(), Some(Error::OutOfBounds));
    let _ = db.arena::<1, 1>(0)?;
    let _ = db.arena::<1, 1>(14)?;
    let _ = db.array::<3>(14)?;
    assert_eq!(
        layout::clear::bind(&db, other.pool_for_worker(0)?).err(),
        Some(Error::ForeignStore)
    );
    assert_eq!(
        layout::regular::bind(&db, db.array::<3>(0)?, other.tvar(15)?).err(),
        Some(Error::ForeignStore)
    );
    let policy = Policy::max_attempts(3)?;
    let mut cx = layout::Context::<B, 17, 17>::new();
    let run = |x| {
        layout::mixed::bind(
            &db,
            db.pool_for_worker(0)?,
            db.array::<3>(0)?,
            db.tvar(14)?,
            x,
        )
    };
    assert_eq!(
        run(u32::MAX)?.run(&mut cx, policy).result,
        Err(Error::Arithmetic)
    );
    assert_eq!(run(9)?.run(&mut cx, policy).result, Ok(9));
    let regular = layout::regular::bind(&db, db.array::<3>(0)?, db.tvar(14)?)?;
    assert_eq!(regular.run(&mut cx, policy).result, Ok(19));
    let call = layout::clear::bind(&db, db.pool_for_worker(7)?)?;
    assert_eq!(call.run(&mut cx, policy).result, Ok(0));
    assert_eq!(
        db.into_values(),
        [0, 0, 9, 9, 0, 5, 0, 0, 0, 0, 0, 0, 0, 2, 10, 0, 0]
    );
    Ok(())
}

fn rollback<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 6, 6>::new();
    let db = Stm::<B, 6>::with_pool::<1, 1, FreeList>(0)?;
    let pool = || db.pool_for_worker(usize::MAX);
    let once = |result| Report {
        result,
        attempts: 1,
        conflicts: 0,
    };
    assert_eq!(
        cycle::bind(&db, pool()?, 0)?.run(&mut cx, policy),
        once(Err(Error::InvalidRef))
    );
    assert_eq!(
        put::bind(&db, pool()?, 41)?.run(&mut cx, policy),
        once(Ok(1))
    );
    assert_eq!(
        put::bind(&db, pool()?, 42)?.run(&mut cx, policy),
        once(Err(Error::WouldBlock))
    );
    for mode in 1..=7 {
        let error = match mode {
            6 => Error::Aborted(7),
            7 => Error::WouldBlock,
            _ => Error::InvalidRef,
        };
        assert_eq!(
            cycle::bind(&db, pool()?, mode)?.run(&mut cx, policy),
            once(Err(error))
        );
        assert_eq!(peek::bind(&db, pool()?)?.run(&mut cx, policy), once(Ok(41)));
    }
    assert_eq!(
        cycle::bind(&db, pool()?, 0)?.run(&mut cx, policy),
        once(Ok(0))
    );
    assert_eq!(take::bind(&db, pool()?)?.run(&mut cx, policy), once(Ok(0)));
    assert_eq!(db.into_values(), [0, 0, 4, 0, 0, 1]);
    Ok(())
}

#[test]
fn reservation_tail_both_links_and_rollback_on_three_backends() -> Result<(), Error> {
    mixed::<GlobalLock>()?;
    mixed::<Norec>()?;
    mixed::<Tl2>()?;
    rollback::<GlobalLock>()?;
    rollback::<Norec>()?;
    rollback::<Tl2>()
}

#[test]
fn ordinary_signatures_work_on_both_stores_and_cannot_alias_a_reservation() -> Result<(), Error> {
    fn run<B: Backend, const N: usize>(
        db: &layout::Stm<B, N, impl stm::Reservation>,
    ) -> Result<(), Error> {
        let a: layout::TArray<'_, B, N, 3> = db.array(0)?;
        let v: layout::TVar<'_, B, N> = db.tvar(2)?;
        let _: layout::TArena<'_, B, N, 1, 1> = db.arena(0)?;
        let call: layout::regular::Call<'_, B, N> = layout::regular::bind::<B, N>(db, a, v)?;
        let mut cx = layout::Context::<B, 1, 0>::new();
        assert_eq!(call.run(&mut cx, Policy::max_attempts(1)?).result, Ok(0));
        Ok(())
    }

    let plain = layout::Stm::<GlobalLock, 14>::new([0; 14]);
    let pooled = layout::Stm::<GlobalLock, 14>::with_pool::<2, 2, FreeList>(3)?;
    run(&plain)?;
    run(&pooled)?;
    // Both handle types now match. A handle for the private head's absolute
    // slot still belongs to the plain store and must fail the identity check.
    assert_eq!(
        layout::regular::bind::<GlobalLock, 14>(&pooled, pooled.array(0)?, plain.tvar(13)?).err(),
        Some(Error::ForeignStore)
    );
    assert_eq!(
        layout::mixed::bind(
            &pooled,
            pooled.pool_for_worker(0)?,
            plain.array(11)?,
            pooled.tvar(0)?,
            1,
        )
        .err(),
        Some(Error::ForeignStore)
    );
    Ok(())
}
