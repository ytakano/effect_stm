#![forbid(unsafe_code)]
// Private copies for physical-image and fault-injection checks.
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/pools.rs");
    include!("../../stm-workloads/src/layout.rs");
    include!("../../stm-workloads/src/words.rs");
}

use crate::images::pools::{Context, Image, Node, cycle, peek, put, take};
use stm::{Backend, Error, FreeList, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};

use crate::images::layout;

#[test]
fn shape_arithmetic_and_free_list_initialization() -> Result<(), Error> {
    type Db = Image<GlobalLock, 15>;
    for error in [
        Db::pool::<0, Node, FreeList>(0).err(),
        Db::pool::<{ u32::MAX }, Node, FreeList>(0).err(),
        Db::pool::<0x7fff_ffff, Node, FreeList>(0).err(),
        Db::pool::<1, Node, FreeList>(usize::MAX).err(),
        Db::pool::<1, Node, FreeList>(usize::MAX - 5).err(),
        Db::pool::<4, Node, FreeList>(1).err(),
    ] {
        assert_eq!(error, Some(Error::OutOfBounds));
    }
    let db = Db::pool::<4, Node, FreeList>(0)?;
    let _ = db.pool_for_worker(usize::MAX);
    assert_eq!(db.image(), [0, 0, 0, 0, 2, 0, 0, 3, 0, 0, 4, 0, 0, 0, 1]);
    let db = Image::<GlobalLock, 771>::pool::<256, Node, FreeList>(0)?;
    let cells = db.image();
    assert_eq!(cells[770], 1);
    assert_eq!(cells[766], 256);
    assert_eq!(cells[769], 0);
    Ok(())
}

fn mixed<B: Backend>() -> Result<(), Error> {
    // The pool owns [3,14), including both endpoints and the private head.
    let db = layout::Image::<B, 17>::pool::<2, layout::Node, FreeList>(3)?;
    let other = layout::Image::<B, 17>::pool::<2, layout::Node, FreeList>(0)?;
    for slot in 3..14 {
        assert_eq!(db.probe(slot).err(), Some(Error::OutOfBounds));
        assert_eq!(db.probe_range::<1>(slot).err(), Some(Error::OutOfBounds));
        assert_eq!(db.probe_arena::<2>(slot).err(), Some(Error::OutOfBounds));
    }
    assert_eq!(db.probe_range::<17>(0).err(), Some(Error::OutOfBounds));
    assert_eq!(db.probe_range::<2>(2).err(), Some(Error::OutOfBounds));
    assert_eq!(db.probe_arena::<2>(1).err(), Some(Error::OutOfBounds));
    let _ = db.probe_arena::<2>(0)?;
    let _ = db.probe_arena::<2>(14)?;
    let _ = db.probe_range::<3>(14)?;
    assert_eq!(
        layout::clear::bind(&db, other.pool_for_worker(0)).err(),
        Some(Error::ForeignStore)
    );
    assert_eq!(
        layout::regular::bind(&db, db.probe_range::<3>(0)?, other.probe(15)?).err(),
        Some(Error::ForeignStore)
    );
    let policy = Policy::max_attempts(3)?;
    let mut cx = layout::Context::<B, 17, 17>::new();
    let run = |x| {
        layout::mixed::bind(
            &db,
            db.pool_for_worker(0),
            db.probe_range::<3>(0)?,
            db.probe(14)?,
            x,
        )
    };
    assert_eq!(
        run(u32::MAX)?.run(&mut cx, policy).result,
        Err(Error::Arithmetic)
    );
    assert_eq!(run(9)?.run(&mut cx, policy).result, Ok(9));
    let regular = layout::regular::bind(&db, db.probe_range::<3>(0)?, db.probe(14)?)?;
    assert_eq!(regular.run(&mut cx, policy).result, Ok(19));
    let call = layout::clear::bind(&db, db.pool_for_worker(7))?;
    assert_eq!(call.run(&mut cx, policy).result, Ok(0));
    assert_eq!(
        db.image(),
        [0, 0, 9, 9, 0, 5, 0, 0, 0, 0, 0, 0, 0, 2, 10, 0, 0]
    );
    Ok(())
}

fn rollback<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<B, 6, 6>::new();
    let db = Image::<B, 6>::pool::<1, Node, FreeList>(0)?;
    let pool = || db.pool_for_worker(usize::MAX);
    let once = |result| Report {
        result,
        attempts: 1,
        conflicts: 0,
    };
    assert_eq!(
        cycle::bind(&db, pool(), 0)?.run(&mut cx, policy),
        once(Err(Error::InvalidRef))
    );
    assert_eq!(
        put::bind(&db, pool(), 41)?.run(&mut cx, policy),
        once(Ok(1))
    );
    assert_eq!(
        put::bind(&db, pool(), 42)?.run(&mut cx, policy),
        once(Err(Error::WouldBlock))
    );
    for mode in 1..=7 {
        let error = match mode {
            6 => Error::Aborted(7),
            7 => Error::WouldBlock,
            _ => Error::InvalidRef,
        };
        assert_eq!(
            cycle::bind(&db, pool(), mode)?.run(&mut cx, policy),
            once(Err(error))
        );
        assert_eq!(peek::bind(&db, pool())?.run(&mut cx, policy), once(Ok(41)));
    }
    assert_eq!(
        cycle::bind(&db, pool(), 0)?.run(&mut cx, policy),
        once(Ok(0))
    );
    assert_eq!(take::bind(&db, pool())?.run(&mut cx, policy), once(Ok(0)));
    assert_eq!(db.image(), [0, 0, 4, 0, 0, 1]);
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
        db: &layout::Image<B, N, impl stm::spi::Reservation>,
    ) -> Result<(), Error> {
        let a: layout::TArray<'_, B, N, 3> = db.probe_range(0)?;
        let v: layout::TVar<'_, B, N> = db.probe(2)?;
        let _: layout::TArena<'_, B, N, 2> = db.probe_arena(0)?;
        let call: layout::regular::Call<'_, B, N> = layout::regular::bind::<B, N>(db, a, v)?;
        let mut cx = layout::Context::<B, 1, 0>::new();
        assert_eq!(call.run(&mut cx, Policy::max_attempts(1)?).result, Ok(0));
        Ok(())
    }

    let plain = layout::Image::<GlobalLock, 14>::install([0; 14], ());
    let pooled = layout::Image::<GlobalLock, 14>::pool::<2, layout::Node, FreeList>(3)?;
    run(&plain)?;
    run(&pooled)?;
    // Both handle types now match. A handle for the private head's absolute
    // slot still belongs to the plain store and must fail the identity check.
    assert_eq!(
        layout::regular::bind::<GlobalLock, 14>(&pooled, pooled.probe_range(0)?, plain.probe(13)?)
            .err(),
        Some(Error::ForeignStore)
    );
    assert_eq!(
        layout::mixed::bind(
            &pooled,
            pooled.pool_for_worker(0),
            plain.probe_range(11)?,
            pooled.probe(0)?,
            1,
        )
        .err(),
        Some(Error::ForeignStore)
    );
    Ok(())
}

#[test]
fn bitmap_reservations_include_every_summary_and_exclude_adjacent_cells() -> Result<(), Error> {
    use crate::images::words;
    use stm::{Bitmap, HierarchicalBitmap};

    macro_rules! check {
        ($policy:ty, $tx:ident, $len:literal, $management:expr) => {{
            let expected = $management;
            let start = 1 + 2 + 3 * $len;
            let end = start + expected.len();
            type Db = words::Image<GlobalLock, { 1 + 2 + 3 * $len + $management.len() + 1 }>;
            assert_eq!(
                Db::pool::<$len, words::Node, $policy>(3).err(),
                Some(Error::OutOfBounds)
            );
            let db = Db::pool::<$len, words::Node, $policy>(1)?;
            let _ = db.probe(0)?;
            let _ = db.probe(end)?;
            for slot in start..end {
                assert_eq!(db.probe(slot).err(), Some(Error::OutOfBounds));
            }
            assert_eq!(db.probe_range::<2>(end - 1).err(), Some(Error::OutOfBounds));
            let mut cx = words::Context::<GlobalLock, 64, 16>::new();
            let policy = Policy::max_attempts(2)?;
            let mut change = |insert| {
                let p = db.pool_for_worker(usize::MAX);
                words::$tx::bind(&db, p, insert)?
                    .run(&mut cx, policy)
                    .result
            };
            assert_eq!(change(0), Err(Error::WouldBlock));
            for _ in 0..$len {
                assert_eq!(change(1), Ok(1));
            }
            assert_eq!(change(1), Err(Error::WouldBlock));
            for _ in 0..$len {
                assert_eq!(change(0), Ok(0));
            }
            assert_eq!(change(0), Err(Error::WouldBlock));
            let cells = db.image();
            assert_eq!(&cells[start..end], &expected);
            assert!(cells[3..start].chunks_exact(3).all(|node| node[0] == 2));
        }};
    }
    const ALL: u32 = u32::MAX;
    const LAST: u32 = ALL >> 1;
    const FLAT_1023: [u32; 32] = {
        let mut a = [ALL; 32];
        a[31] = LAST;
        a
    };
    const FLAT_1025: [u32; 33] = {
        let mut a = [ALL; 33];
        a[32] = 1;
        a
    };
    const TREE_1023: [u32; 33] = {
        let mut a = [ALL; 33];
        a[31] = LAST;
        a
    };
    const TREE_1025: [u32; 36] = {
        let mut a = [ALL; 36];
        a[32] = 1;
        a[34] = 1;
        a[35] = 3;
        a
    };
    check!(Bitmap, change31, 31, [LAST]);
    check!(Bitmap, change32, 32, [ALL]);
    check!(Bitmap, change33, 33, [ALL, 1]);
    check!(Bitmap, change1023, 1023, FLAT_1023);
    check!(Bitmap, change1024, 1024, [ALL; 32]);
    check!(Bitmap, change1025, 1025, FLAT_1025);
    check!(HierarchicalBitmap, change31, 31, [LAST]);
    check!(HierarchicalBitmap, change32, 32, [ALL]);
    check!(HierarchicalBitmap, change33, 33, [ALL, 1, 3]);
    check!(HierarchicalBitmap, change1023, 1023, TREE_1023);
    check!(HierarchicalBitmap, change1024, 1024, [ALL; 33]);
    check!(HierarchicalBitmap, change1025, 1025, TREE_1025);
    Ok(())
}

#[test]
fn worker_lists_initialize_uneven_partitions_and_reserve_all_heads() -> Result<(), Error> {
    use stm::WorkerFreeList;
    type Db = Image<GlobalLock, 28>;
    for e in [
        Db::pool::<7, Node, WorkerFreeList<0>>(0).err(),
        Db::pool::<7, Node, WorkerFreeList<8>>(0).err(),
        Db::pool::<7, Node, WorkerFreeList<{ u32::MAX }>>(0).err(),
        Db::pool::<7, Node, WorkerFreeList<3>>(3).err(),
        Db::pool::<0x7fff_ffff, Node, WorkerFreeList<0x7fff_ffff>>(0).err(),
    ] {
        assert_eq!(e, Some(Error::OutOfBounds));
    }
    let db = Db::pool::<7, Node, WorkerFreeList<3>>(1)?;
    let _ = db.probe(0)?;
    let _ = db.probe(27)?;
    for slot in 24..27 {
        assert_eq!(db.probe(slot).err(), Some(Error::OutOfBounds));
    }
    assert_eq!(db.probe_range::<2>(26).err(), Some(Error::OutOfBounds));
    assert_eq!(db.probe_arena::<2>(25).err(), Some(Error::OutOfBounds));
    let cells = db.image();
    assert_eq!(&cells[24..27], &[1, 2, 3]);
    for (node, next) in cells[3..24]
        .as_chunks::<3>()
        .0
        .iter()
        .copied()
        .zip([4, 5, 6, 7, 0, 0, 0])
    {
        assert_eq!(node, [0, 0, next]);
    }
    let db = Image::<GlobalLock, 774>::pool::<256, Node, WorkerFreeList<4>>(0)?;
    assert_eq!(&db.image()[770..], &[1, 2, 3, 4]);
    Ok(())
}

#[test]
fn two_lists_return_to_the_original_partition_before_reallocating() -> Result<(), Error> {
    use stm::WorkerFreeList;
    let db = layout::Image::<GlobalLock, 17>::pool::<2, layout::Node, WorkerFreeList<2>>(3)?;
    let mut cx = layout::Context::<GlobalLock, 17, 17>::new();
    let policy = Policy::max_attempts(1)?;
    let call = layout::mixed::bind(
        &db,
        db.pool_for_worker(usize::MAX),
        db.probe_range(0)?,
        db.probe(15)?,
        9,
    )?;
    assert_eq!(call.run(&mut cx, policy).result, Ok(9));
    // Worker 0 frees node 2, then allocates its own preferred node 1.
    let call = layout::clear::bind(&db, db.pool_for_worker(0))?;
    assert_eq!(call.run(&mut cx, policy).result, Ok(0));
    assert_eq!(
        db.image(),
        [0, 0, 9, 5, 0, 3, 0, 0, 0, 2, 9, 0, 0, 0, 2, 10, 0]
    );
    Ok(())
}
