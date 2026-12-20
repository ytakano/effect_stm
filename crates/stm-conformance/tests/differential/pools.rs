//! Use the public generated API even for a store initialized by a test fixture.
//! In particular, the generated call still binds the pool and the worker.
use super::*;
use crate::fixture::{Fixture, from_snapshot};
use crate::pool_oracle::{Request, Scheme, Stack, Strategy, for_managers};
use stm::FreeList;
use stm_workloads::pools;
include!("enum_pool.rs");

fn policy_for<M: Strategy>() -> stm_ir::PoolPolicy {
    match M::SCHEME {
        Scheme::List => stm_ir::PoolPolicy::FreeList,
        Scheme::Bitmap => stm_ir::PoolPolicy::Bitmap,
        Scheme::Hierarchy => stm_ir::PoolPolicy::HierarchicalBitmap,
        Scheme::Workers(n) => stm_ir::PoolPolicy::WorkerFreeList(n as u32),
    }
}

macro_rules! pool_definition {
    ($module:ident::$tx:ident, $manager:ty, $inputs:expr) => {{
        // Default workloads may mix pool lengths in a single module.
        // Check the concrete split of the selected transaction below.
        let selection = match policy_for::<$manager>() {
            stm_ir::PoolPolicy::WorkerFreeList(_) => stm_compiler::Selection::WorkerLists,
            other => other.into(),
        };
        pool_definition!($module::$tx, $manager, $inputs, selection)
    }};
    ($module:ident::$tx:ident, $manager:ty, $inputs:expr, $selection:expr) => {{
        type Bounds = $module::$tx::Bounds<$manager>;
        let def = Definition::for_policy(
            include_str!(concat!(
                "../../../stm-workloads/src/",
                stringify!($module),
                ".rs"
            )),
            stringify!($tx),
            Bounds::PROGRAM_HASH,
            Bounds::K,
            $inputs,
            $selection,
        );
        assert_eq!(def.program().pool_policy(), policy_for::<$manager>());
        assert_eq!(Bounds::READ_BOUND, def.program().effects().read_bound());
        assert_eq!(Bounds::WRITE_BOUND, def.program().effects().write_bound());
        def
    }};
}

macro_rules! pool_case {
    ($module:ident::$tx:ident, $manager:ty, $l:literal, $d:literal, $r:literal, $w:literal,
        $initial:expr, $base:expr, $worker:expr, [$($arg:expr),*], $result:expr $(, $selection:expr)?) => {{
        let initial = $initial;
        let base = $base;
        let worker = $worker;
        let def = pool_definition!($module::$tx, $manager, vec![Input::Pool { base, worker }, $(Scalar($arg)),*] $(, $selection)?);
        exercise::<$r, $w, _, _>(def, initial, |policy| {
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
    ($manager:ty, $tx:ident, $r:literal, $w:literal, $initial:expr, $worker:expr, $args:tt, $result:expr) => {
        pool_case!(
            pools::$tx,
            $manager,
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
fn g02_g04_enum_arm_cannot_invalidate_the_destination_and_publish_a_write() {
    use edit::Action::{Remove, Set};
    use stm_reference::Scalar::U32;

    let mut hashes = std::collections::BTreeSet::new();
    for_managers!(1, |M| {
        type Bounds = edit::apply::Bounds<M>;
        assert!(hashes.insert(Bounds::PROGRAM_HASH));
        for (action, tag, fields) in [(Set { next: 9 }, 0, vec![U32(9)]), (Remove, 1, vec![])] {
            let mut d = Definition::for_policy(
                include_str!("enum_pool.rs"),
                "apply",
                Bounds::PROGRAM_HASH,
                Bounds::K,
                vec![Input::Pool { base: 1, worker: 0 }],
                policy_for::<M>(),
            );
            let id = d.program().type_id("Action").unwrap();
            d.inputs.push(Input::Enum {
                id,
                tag,
                fields: fields.clone(),
            });
            let expected = match action {
                Set { .. } => Ok(Output::Enum { id, tag, fields }),
                Remove => Err(Fault::InvalidRef),
            };
            let trace = exercise::<6, 6, _, _>(
                d,
                FULL,
                |policy| {
                    let db = from_snapshot(FULL, || {
                        edit::Stm::<Fixture<Mock>, 8>::with_pool::<1, 1, M>(1).unwrap()
                    });
                    let r = edit::apply::bind(&db, db.pool_for_worker(0).unwrap(), action)
                        .unwrap()
                        .run(&mut edit::Context::<_, 6, 6>::new(), policy);
                    (
                        mapped(r, |out| match out {
                            Set { next } => Output::Enum {
                                id,
                                tag: 0,
                                fields: vec![U32(next)],
                            },
                            Remove => Output::Enum {
                                id,
                                tag: 1,
                                fields: vec![],
                            },
                        }),
                        db.into_values(),
                    )
                },
                expected,
            );
            if action == Remove {
                assert_eq!(trace.attempts[0].writes[&6], 1);
                assert_eq!(trace.cells, FULL);
            } else {
                assert_eq!(trace.cells, [41, 3, 0, 3, 9, 0, 0, 42]);
            }
        }
    });
}

#[test]
fn g02_g04_last_free_node_and_reuse() {
    for_managers!(1, |M| {
        use Fault::*;
        let put = one!(M, put, 6, 6, EMPTY, usize::MAX, [37], Ok(1));
        assert_eq!(put.cells, FULL);
        one!(M, put, 6, 6, FULL, 1, [38], Err(WouldBlock));
        one!(M, peek, 6, 0, EMPTY, 0, [], Err(WouldBlock));
        one!(M, peek, 6, 0, FULL, 0, [], Ok(37));
        one!(M, take, 6, 6, EMPTY, 0, [], Err(WouldBlock));
        let take = one!(M, take, 6, 6, FULL, 0, [], Ok(37));
        assert_eq!(take.cells, FREE);
        let again = one!(M, put, 6, 6, FREE, 1, [99], Ok(1));
        assert_eq!(again.cells, [41, 5, 0, 5, 99, 0, 0, 42]);
        // The root, live state and payload occupy three distinct read entries.
        // Repeated checks of the same generation do not require a fourth.
        one!(M, peek, 2, 0, FULL, 0, [], Err(ReadFull));
        one!(M, peek, 3, 0, FULL, 0, [], Ok(37));
        one!(M, put, 0, 0, EMPTY, 0, [37], Err(ReadFull));
        one!(M, put, 6, 1, EMPTY, 0, [37], Err(WriteFull));
        one!(M, put, 6, 4, EMPTY, 0, [37], Err(WriteFull));
        one!(M, take, 6, 2, FULL, 0, [], Err(WriteFull));
    });
}

#[test]
fn g02_g04_stale_reference_after_free_and_after_reallocation() {
    for_managers!(1, |M| {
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
            let trace = one!(M, cycle, 6, 6, FULL, 3, [mode], result);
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
        one!(M, cycle, 6, 6, EMPTY, 0, [0], Err(InvalidRef));
        one!(M, cycle, 6, 4, FULL, 0, [0], Err(WriteFull));
    });
}

#[test]
fn g02_g04_bad_codes_and_generation_limit() {
    for_managers!(1, |M| {
        use Fault::*;
        for (code, state) in [(1, 3), (2, 3), (3, 2), (3, 5), (5, 3), (u32::MAX, 3)] {
            let mut damaged = FULL;
            damaged[1] = code;
            damaged[3] = state;
            one!(M, peek, 6, 0, damaged, 0, [], Err(InvalidRef));
            one!(M, take, 6, 6, damaged, 0, [], Err(InvalidRef));
        }
        let mut last = FREE;
        last[3] = u32::MAX - 3;
        let trace = one!(M, put, 6, 6, last, 0, [61], Ok(1));
        let live = [41, u32::MAX, 0, u32::MAX, 61, 0, 0, 42];
        assert_eq!(trace.cells, live);
        one!(M, cycle, 6, 6, live, 0, [0], Err(GenerationExhausted));
        let freed = one!(M, take, 6, 6, live, 0, [], Ok(61));
        assert_eq!(freed.cells, [41, 0, 0, u32::MAX - 1, 61, 0, 1, 42]);
        one!(M, put, 6, 6, freed.cells, 0, [99], Err(GenerationExhausted));
    });
}

#[test]
fn g02_g04_stack_of_four_exhaustion_and_reuse() {
    for_managers!(4, |M| {
        use Request::*;
        let mut stack = Stack::<4>::new(M::SCHEME);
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
            let result = stack.apply_for(usize::MAX, request).map_err(|e| {
                assert_eq!(e, stm::Error::WouldBlock);
                Fault::WouldBlock
            });
            let trace = match request {
                Put(x) => pool_case!(
                    pools::put4,
                    M,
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
                Take => pool_case!(pools::take4, M, 4, 1, 18, 18, cells, 1, 2, [], result),
                _ => unreachable!(),
            };
            assert_eq!(trace.cells, stack.cells(1));
            stack.check(&trace.cells, 1);
        }
    });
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
    for_managers!(4, |M| {
        let initial = Stack::<4>::new(M::SCHEME).cells::<20>(1);
        let worker = usize::MAX;
        let d = pool_definition!(
            pools::put4,
            M,
            vec![Input::Pool { base: 1, worker }, Scalar(73)]
        );
        let mut case = Case::new(initial, &d.inputs);
        let mut usage = Usage::new();
        let run = |policy| {
            let db = from_snapshot(initial, || {
                pools::Stm::<Fixture<Mock>, 20>::with_pool::<4, 1, M>(1).unwrap()
            });
            let call = pools::put4::bind(&db, db.pool_for_worker(worker).unwrap(), 73).unwrap();
            (
                call.run(&mut pools::Context::<_, 18, 18>::new(), policy),
                db.into_values(),
            )
        };
        let (baseline, _) = compare::<18, 18, _, _>(&d, &case, run, &mut usage);
        // A competing transaction can temporarily exhaust the preferred
        // worker list. The first attempt then wraps from list 3 to list 0.
        // Other policies simply observe node 2 as the new first candidate.
        let (observed, aborted_root, final_root) = match M::SCHEME {
            Scheme::Workers(4) => (0, 9, 12),
            _ => (2, 10, 9),
        };
        case.script.insert((1, 1), Action::Read(observed));
        let (first, steps) = compare::<18, 18, _, _>(&d, &case, run, &mut usage);
        let commit = first.attempts[0].events.len() - 1;
        assert_eq!(first.attempts[0].events[commit], Event::Commit(Ok(())));
        case.script
            .insert((1, commit), Action::Conflict(ConflictReason::Validation));
        case.limit = 2;
        for budget in 0..=d.k + 1 {
            case.budget = budget;
            let (trace, _) = compare::<18, 18, _, _>(&d, &case, run, &mut usage);
            if budget >= steps[0] {
                assert_eq!(
                    trace.outcome,
                    Outcome {
                        result: Ok(1),
                        attempts: 2,
                        conflicts: 1
                    }
                );
                assert_eq!(trace.attempts[0].writes.get(&1), Some(&aborted_root));
                assert_eq!(trace.attempts[1].writes.get(&1), Some(&final_root));
                assert_eq!(trace.attempts[1], baseline.attempts[0]);
                assert_eq!(trace.cells, baseline.cells);
            } else {
                assert_eq!(trace.outcome.result, Err(Fault::Budget));
            }
        }
        println!("bounds pools::put4 retry K={} observed={usage:?}", d.k);
    });
}

#[test]
fn g02_g04_pool_tail_and_sibling_regions() {
    for_managers!(2, |M| {
        use stm_workloads::layout;
        let mut model = crate::pool_oracle::Allocator::<2, 2>::new(M::SCHEME);
        let initial = model.cells::<18>(3, 0, 0);
        let i = model.allocate(0).unwrap();
        model.values[i] = 9;
        model.links[i][1] = model.code(i);
        let mut ready = model.cells::<18>(3, 0, model.code(i));
        ready[2] = 9;
        ready[15] = 10;
        fn mixed<const W: usize>(
            initial: [u32; 18],
            x: u32,
            result: Result<u32, Fault>,
        ) -> Trace<18> {
            let d = pool_definition!(
                layout::mixed,
                M,
                vec![
                    Input::Pool { base: 3, worker: 0 },
                    Array(0),
                    Slot(15),
                    Scalar(x)
                ]
            );
            exercise::<18, W, _, _>(
                d,
                initial,
                |policy| {
                    let db = layout::Stm::<Mock, 18>::with_pool::<2, 2, M>(3).unwrap();
                    let call = layout::mixed::bind(
                        &db,
                        db.pool_for_worker(0).unwrap(),
                        db.array(0).unwrap(),
                        db.tvar(15).unwrap(),
                        x,
                    )
                    .unwrap();
                    (
                        call.run(&mut layout::Context::<_, 18, W>::new(), policy),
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
        let trace = pool_case!(layout::clear, M, 2, 2, 18, 18, ready, 3, 7, [], Ok(0));
        model.release(i);
        let j = model.allocate(7).unwrap();
        let mut cleared = model.cells::<18>(3, model.code(j), 0);
        cleared[2] = 9;
        cleared[15] = 10;
        assert_eq!(trace.cells, cleared);
        model.audit(&trace.cells, 3);
        pool_case!(
            layout::clear,
            M,
            2,
            2,
            18,
            18,
            initial,
            3,
            7,
            [],
            Err(Fault::InvalidRef)
        );
        for (x, result) in [(10, Ok(19)), (u32::MAX, Err(Fault::Arithmetic))] {
            let mut cells = ready;
            cells[15] = x;
            plain!(
                layout::regular,
                2,
                0,
                cells,
                result,
                [Array(0), Slot(15)],
                |db| [db.array(0).unwrap(), db.tvar(15).unwrap()]
            );
        }
    });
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

#[path = "words.rs"]
mod words;

#[path = "workers.rs"]
mod workers;

#[path = "structures.rs"]
mod structure_cases;

#[path = "chains.rs"]
mod chain_cases;

#[path = "catalog.rs"]
mod catalog_cases;

#[path = "samples.rs"]
mod sample_cases;
