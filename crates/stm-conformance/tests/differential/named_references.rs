use super::*;
use crate::fixture::{Fixture, from_snapshot};
use stm::FreeList;
use stm_workloads::named_references::{self, Context, Node, Stm, pair, stale};

#[test]
fn embedded_references_survive_whole_node_copies_but_not_reallocation() {
    let empty = [0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 1];
    let live = [5, 0, 3, 6, 7, 2, 1, 0, 3, 0, 0, 0, 0, 5, 0];
    macro_rules! run {
        ($tx:ident, $initial:expr, $expected:expr) => {{
            type Bounds = $tx::Bounds<FreeList>;
            let d = Definition::compile(
                include_str!("../../../stm-workloads/src/named_references.rs"),
                stringify!($tx),
                Bounds::PROGRAM_HASH,
                Bounds::K,
                vec![Input::Pool { base: 0, worker: 0 }],
            );
            exercise::<16, 16, _, _>(
                d,
                $initial,
                |policy| {
                    let db = from_snapshot($initial, || {
                        Stm::<Fixture<Mock>, 15>::with_typed_pool::<2, Node, FreeList>(0).unwrap()
                    });
                    let mut cx = Context::<_, 16, 16>::new();
                    let r = $tx::bind(&db, db.pool_for_worker(0).unwrap())
                        .unwrap()
                        .run(&mut cx, policy);
                    (r, db.into_values())
                },
                $expected,
            )
        }};
    }
    assert_eq!(run!(pair, empty, Ok(7)).cells, live);
    assert_eq!(run!(stale, live, Err(Fault::InvalidRef)).cells, live);
    let mut invalid = live;
    invalid[3] = 10;
    assert_eq!(run!(stale, invalid, Err(Fault::InvalidRef)).cells, invalid);
}

#[test]
fn named_reference_fields_can_precede_and_follow_a_nested_record() {
    let initial = [1, 2, 11, 2, 1, 0, 0, 22, 0, 0, 1];
    let d = definition!(named_references::swap, vec![Input::Arena(0)]);
    let trace = exercise::<10, 10, _, _>(
        d,
        initial,
        |policy| {
            let db = Stm::<Mock, 11>::with_typed_arena_initial::<2, Node>(0, initial).unwrap();
            let mut cx = Context::<_, 10, 10>::new();
            let r = named_references::swap::bind(&db, db.typed_arena().unwrap())
                .unwrap()
                .run(&mut cx, policy);
            (mapped(r, Output::U64), db.into_values())
        },
        Ok(Output::U64(4294967298)),
    );
    assert_eq!(trace.cells, [1, 0, 22, 0, 0, 1, 2, 11, 2, 1, 0]);
    for offset in [0, 1, 5, 6, 10] {
        let mut malformed = initial;
        malformed[offset] = 3;
        assert_eq!(
            Stm::<Mock, 11>::with_typed_arena_initial::<2, Node>(0, malformed).err(),
            Some(stm::Error::OutOfBounds)
        );
    }
}

#[test]
fn live_and_stale_references_on_every_backend() {
    fn check<B: stm::Backend>() {
        let db = Stm::<B, 15>::with_typed_pool::<2, Node, FreeList>(0).unwrap();
        let policy = Policy::max_attempts(2).unwrap();
        let mut cx = Context::<B, 16, 16>::new();
        let handle = || db.pool_for_worker(0).unwrap();
        assert_eq!(
            pair::bind(&db, handle())
                .unwrap()
                .run(&mut cx, policy)
                .result,
            Ok(7)
        );
        for _ in 0..2 {
            let report = stale::bind(&db, handle()).unwrap().run(&mut cx, policy);
            assert_eq!(report.result, Err(stm::Error::InvalidRef));
            assert_eq!((report.attempts, report.conflicts), (1, 0));
        }
        assert_eq!(
            db.into_values(),
            [5, 0, 3, 6, 7, 2, 1, 0, 3, 0, 0, 0, 0, 5, 0]
        );
    }
    crate::backends::for_backends!(B => check::<B>());
}
