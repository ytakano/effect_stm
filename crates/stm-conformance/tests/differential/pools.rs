//! Use the public generated API even for a store initialized by a test fixture.
//! In particular, the generated call still binds the pool and the worker.
use super::*;
use crate::fixture::{Fixture, from_snapshot};
use crate::pool_oracle::{Request, Stack};
use stm::FreeList;
use stm_workloads::pools;

macro_rules! pool_case {
    ($module:ident::$tx:ident, $manager:ty, $l:literal, $d:literal, $r:literal, $w:literal,
        $initial:expr, $base:expr, $worker:expr, [$($arg:expr),*], $result:expr) => {{
        let initial = $initial;
        let base = $base;
        let worker = $worker;
        type Bounds = $module::$tx::Bounds<$manager>;
        let def = definition!($module::$tx, vec![Input::Pool { base, worker }, $(Scalar($arg)),*]);
        assert_eq!(Bounds::K, def.k);
        assert_eq!(Bounds::PROGRAM_HASH, def.hash);
        assert_eq!(Bounds::READ_BOUND, def.program().effects().read_bound());
        assert_eq!(Bounds::WRITE_BOUND, def.program().effects().write_bound());
        exercise::<$r, $w, _>(def, initial, |policy| {
            let db = from_snapshot(initial, || {
                $module::Stm::<Fixture<Mock>, _>::with_pool::<$l, $d, $manager>(base).unwrap()
            });
            let pool = db.pool_for_worker(worker).unwrap();
            let call = $module::$tx::bind(&db, pool, $($arg),*).unwrap();
            (call.run(&mut $module::Context::<_, $r, $w>::new(), policy), db.into_values())
        }, $result)
    }};
}

// One-node fixtures reserve the six cells between two sentinels.
macro_rules! one {
    ($tx:ident, $r:literal, $w:literal, $initial:expr, $worker:expr, $args:tt, $result:expr) => {
        pool_case!(
            pools::$tx,
            FreeList,
            1,
            1,
            $r,
            $w,
            $initial,
            1,
            $worker,
            $args,
            $result
        )
    };
}

const EMPTY: [u32; 8] = [41, 0, 0, 0, 0, 0, 1, 42];
const FULL: [u32; 8] = [41, 3, 0, 3, 37, 0, 0, 42];
const FREE: [u32; 8] = [41, 0, 0, 2, 37, 0, 1, 42];

#[test]
fn g02_g04_last_free_node_and_reuse() {
    use Fault::*;
    let put = one!(put, 6, 6, EMPTY, usize::MAX, [37], Ok(1));
    assert_eq!(put.cells, FULL);
    one!(put, 6, 6, FULL, 1, [38], Err(WouldBlock));
    one!(peek, 6, 0, EMPTY, 0, [], Err(WouldBlock));
    one!(peek, 6, 0, FULL, 0, [], Ok(37));
    one!(take, 6, 6, EMPTY, 0, [], Err(WouldBlock));
    let take = one!(take, 6, 6, FULL, 0, [], Ok(37));
    assert_eq!(take.cells, FREE);
    let again = one!(put, 6, 6, FREE, 1, [99], Ok(1));
    assert_eq!(again.cells, [41, 5, 0, 5, 99, 0, 0, 42]);
    // The root, live state and payload occupy three distinct read entries.
    // Repeated checks of the same generation do not require a fourth.
    one!(peek, 2, 0, FULL, 0, [], Err(ReadFull));
    one!(peek, 3, 0, FULL, 0, [], Ok(37));
    one!(put, 0, 0, EMPTY, 0, [37], Err(ReadFull));
    one!(put, 6, 1, EMPTY, 0, [37], Err(WriteFull));
    one!(put, 6, 4, EMPTY, 0, [37], Err(WriteFull));
    one!(take, 6, 2, FULL, 0, [], Err(WriteFull));
}

#[test]
fn g02_g04_stale_reference_after_free_and_after_reallocation() {
    use Fault::*;
    for (mode, result) in [
        (0, Ok(0)),
        (1, Err(InvalidRef)), // A helper has freed the destination.
        (2, Err(InvalidRef)), // Double free.
        (3, Err(InvalidRef)), // Dereference a free node.
        (4, Err(InvalidRef)), // Dereference a node in its next generation.
        (5, Err(InvalidRef)), // Store the previous generation as a link.
        (6, Err(Aborted(7))),
        (7, Err(WouldBlock)),
    ] {
        let trace = one!(cycle, 6, 6, FULL, 3, [mode], result);
        if mode == 0 {
            assert_eq!(trace.cells, [41, 5, 0, 5, 0, 0, 0, 42]);
        } else {
            assert_eq!(trace.cells, FULL);
        }
        assert_eq!(
            trace.attempts[0].writes.get(&6),
            Some(&u32::from((1..=3).contains(&mode)))
        );
    }
    one!(cycle, 6, 6, EMPTY, 0, [0], Err(InvalidRef));
    one!(cycle, 6, 4, FULL, 0, [0], Err(WriteFull));
}

#[test]
fn g02_g04_bad_codes_and_generation_limit() {
    use Fault::*;
    for (code, state) in [(1, 3), (2, 3), (3, 2), (3, 5), (5, 3), (u32::MAX, 3)] {
        let mut damaged = FULL;
        damaged[1] = code;
        damaged[3] = state;
        one!(peek, 6, 0, damaged, 0, [], Err(InvalidRef));
        one!(take, 6, 6, damaged, 0, [], Err(InvalidRef));
    }
    let mut last = FREE;
    last[3] = u32::MAX - 3;
    let trace = one!(put, 6, 6, last, 0, [61], Ok(1));
    let live = [41, u32::MAX, 0, u32::MAX, 61, 0, 0, 42];
    assert_eq!(trace.cells, live);
    one!(cycle, 6, 6, live, 0, [0], Err(GenerationExhausted));
    let freed = one!(take, 6, 6, live, 0, [], Ok(61));
    assert_eq!(freed.cells, [41, 0, 0, u32::MAX - 1, 61, 0, 1, 42]);
    one!(put, 6, 6, freed.cells, 0, [99], Err(GenerationExhausted));
}

#[test]
fn g02_g04_stack_of_four_exhaustion_and_reuse() {
    use Request::*;
    let mut stack = Stack::<4>::empty();
    for request in [
        Take,
        Put(42),
        Put(9),
        Put(u32::MAX),
        Put(0),
        Put(2),
        Take,
        Take,
        Put(3),
        Take,
        Take,
        Take,
        Take,
    ] {
        let cells = stack.cells::<20>(1);
        let result = stack.apply(request).map_err(|_| Fault::WouldBlock);
        let trace = match request {
            Put(x) => pool_case!(
                pools::put4,
                FreeList,
                4,
                1,
                18,
                18,
                cells,
                1,
                usize::MAX,
                [x],
                result
            ),
            Take => pool_case!(
                pools::take4,
                FreeList,
                4,
                1,
                18,
                18,
                cells,
                1,
                2,
                [],
                result
            ),
            _ => unreachable!(),
        };
        assert_eq!(trace.cells, stack.cells(1));
        stack.check(&trace.cells, 1);
    }
}

#[test]
fn g02_g04_corrupt_free_list_and_an_exhausted_first_candidate() {
    for (slot, value, reason) in [
        (15, 5, Fault::InvalidRef),
        (3, 3, Fault::InvalidRef),
        (3, 0x4000_0000, Fault::InvalidRef),
        (5, 1, Fault::InvalidRef),
        (5, u32::MAX, Fault::InvalidRef),
        (3, 0x3fff_fffe, Fault::GenerationExhausted),
    ] {
        let mut cells = Stack::<4>::empty().cells::<20>(1);
        cells[slot] = value;
        let trace = pool_case!(
            pools::put4,
            FreeList,
            4,
            1,
            18,
            18,
            cells,
            1,
            0,
            [14],
            Err(reason)
        );
        // The second node is available, but the operation cannot skip the
        // selected candidate on a generation or state error.
        assert!(!trace.attempts[0].reads.contains_key(&6));
    }
}

#[test]
fn g03_g04_retry_reselects_the_candidate() {
    let initial = Stack::<4>::empty().cells::<20>(1);
    let worker = usize::MAX;
    let d = definition!(
        pools::put4,
        vec![Input::Pool { base: 1, worker }, Scalar(73)]
    );
    let mut case = Case::new(initial, &d.inputs);
    let mut usage = Usage::new();
    let run = |policy| {
        let db = from_snapshot(initial, || {
            pools::Stm::<Fixture<Mock>, 20>::with_pool::<4, 1, FreeList>(1).unwrap()
        });
        let call = pools::put4::bind(&db, db.pool_for_worker(worker).unwrap(), 73).unwrap();
        (
            call.run(&mut pools::Context::<_, 18, 18>::new(), policy),
            db.into_values(),
        )
    };
    let (baseline, steps) = compare::<18, 18, _>(&d, &case, run, &mut usage);
    let commit = baseline.attempts[0].events.len() - 1;
    assert_eq!(baseline.attempts[0].events[commit], Event::Commit(Ok(())));
    case.script = Script::from([
        ((1, 1), Action::Read(2)),
        ((1, commit), Action::Conflict(ConflictReason::Validation)),
    ]);
    case.limit = 2;
    for budget in 0..=d.k + 1 {
        case.budget = budget;
        let (trace, _) = compare::<18, 18, _>(&d, &case, run, &mut usage);
        if budget >= steps[0] {
            assert_eq!(
                trace.outcome,
                Outcome {
                    result: Ok(1),
                    attempts: 2,
                    conflicts: 1
                }
            );
            assert_eq!(trace.attempts[0].writes.get(&1), Some(&10));
            assert_eq!(trace.attempts[1].writes.get(&1), Some(&9));
            assert_eq!(trace.attempts[1], baseline.attempts[0]);
            assert_eq!(trace.cells, baseline.cells);
        } else {
            assert_eq!(trace.outcome.result, Err(Fault::Budget));
        }
    }
    println!("bounds pools::put4 retry K={} observed={usage:?}", d.k);
}

#[test]
fn g02_g04_pool_tail_and_sibling_regions() {
    use stm_workloads::layout;
    let initial = [0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 1, 0, 0, 0];
    let ready = [0, 0, 9, 0, 5, 3, 9, 0, 5, 0, 0, 0, 0, 2, 10, 0, 0];
    fn mixed<const W: usize>(initial: [u32; 17], x: u32, result: Result<u32, Fault>) -> Trace<17> {
        let d = definition!(
            layout::mixed,
            vec![
                Input::Pool { base: 3, worker: 1 },
                Array(0),
                Slot(14),
                Scalar(x)
            ]
        );
        exercise::<17, W, _>(
            d,
            initial,
            |policy| {
                let db = layout::Stm::<Mock, 17>::with_pool::<2, 2, FreeList>(3).unwrap();
                let call = layout::mixed::bind(
                    &db,
                    db.pool_for_worker(1).unwrap(),
                    db.array(0).unwrap(),
                    db.tvar(14).unwrap(),
                    x,
                )
                .unwrap();
                (
                    call.run(&mut layout::Context::<_, 17, W>::new(), policy),
                    db.into_values(),
                )
            },
            result,
        )
    }
    let full = mixed::<7>(initial, 9, Err(Fault::WriteFull));
    assert_eq!(full.attempts[0].writes.len(), 7);
    for (x, result) in [(9, Ok(9)), (u32::MAX, Err(Fault::Arithmetic))] {
        let trace = mixed::<8>(initial, x, result);
        if result.is_ok() {
            assert_eq!(trace.cells, ready);
        }
    }
    let trace = pool_case!(
        layout::clear,
        FreeList,
        2,
        2,
        17,
        17,
        ready,
        3,
        7,
        [],
        Ok(0)
    );
    assert_eq!(
        trace.cells,
        [0, 0, 9, 9, 0, 5, 0, 0, 0, 0, 0, 0, 0, 2, 10, 0, 0]
    );
    pool_case!(
        layout::clear,
        FreeList,
        2,
        2,
        17,
        17,
        initial,
        3,
        7,
        [],
        Err(Fault::InvalidRef)
    );
    for (x, result) in [(10, Ok(19)), (u32::MAX, Err(Fault::Arithmetic))] {
        let mut cells = ready;
        cells[14] = x;
        plain!(
            layout::regular,
            2,
            0,
            cells,
            result,
            [Array(0), Slot(14)],
            |db| [db.array(0).unwrap(), db.tvar(14).unwrap()]
        );
    }
}

#[test]
fn g02_g04_log_capacity_after_free_list_changes() {
    use Fault::*;
    use stm_workloads::layout;
    let initial = Stack::<4>::empty().cells::<15>(0);
    let failed = pool_case!(
        pools::put4,
        FreeList,
        4,
        1,
        3,
        5,
        initial,
        0,
        0,
        [9],
        Err(ReadFull)
    );
    assert_eq!(
        failed.attempts[0].writes,
        BTreeMap::from([(14, 2), (2, 3), (3, 0), (4, 0)])
    );
    let ok = pool_case!(pools::put4, FreeList, 4, 1, 4, 5, initial, 0, 0, [9], Ok(1));
    assert_eq!(ok.attempts[0].reads.len(), 4);
    let failed = pool_case!(
        pools::take4,
        FreeList,
        4,
        1,
        5,
        3,
        ok.cells,
        0,
        1,
        [],
        Err(WriteFull)
    );
    assert_eq!(failed.attempts[0].writes.len(), 3);
    pool_case!(
        pools::take4,
        FreeList,
        4,
        1,
        5,
        4,
        ok.cells,
        0,
        1,
        [],
        Ok(9)
    );
    let ready = [0, 0, 9, 0, 5, 3, 9, 0, 5, 0, 0, 0, 0, 2, 10, 0, 0];
    let failed = pool_case!(
        layout::clear,
        FreeList,
        2,
        2,
        17,
        6,
        ready,
        3,
        0,
        [],
        Err(WriteFull)
    );
    assert_eq!(failed.attempts[0].writes.len(), 6);
    plain!(
        layout::regular,
        1,
        0,
        ready,
        Err(ReadFull),
        [Array(0), Slot(14)],
        |db| [db.array(0).unwrap(), db.tvar(14).unwrap()]
    );
    plain!(
        layout::regular,
        1,
        0,
        ready,
        Ok(18),
        [Array(0), Slot(2)],
        |db| [db.array(0).unwrap(), db.tvar(2).unwrap()]
    );
}
