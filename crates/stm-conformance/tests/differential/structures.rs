use super::*;
use crate::structure_oracle::{CHAINS, Kind, Model, Op::*, TREES};
use stm_workloads::structures;

// Worker 0 must skip the occupied lists in a nonempty fixture.
fn prepare(
    kind: Kind,
    scheme: Scheme,
    values: &[u32],
    op: crate::structure_oracle::Op,
) -> (Model, [u32; 20], Result<u32, Fault>) {
    let mut model = Model::seeded(kind, scheme, values);
    let initial = model.cells(1);
    let expected = model.apply(0, op).map_err(|error| match error {
        stm::Error::WouldBlock => Fault::WouldBlock,
        stm::Error::Aborted(code) => Fault::Aborted(code),
        other => panic!("unexpected model error {other:?}"),
    });
    (model, initial, expected)
}

#[test]
fn g02_g04_stack_queue_and_list() {
    for_managers!(4, |M| {
        for &(kind, values, op) in CHAINS {
            let (model, initial, expected) = prepare(kind, M::SCHEME, values, op);
            macro_rules! run {
                ($tx:ident $(, $arg:expr)?) => {
                    pool_case!(structures::$tx, M, 4, 1, 18, 18, initial, 1, 0, [$($arg)?], expected)
                };
            }
            let trace = match op {
                Push(x) => run!(push, x),
                Pop => run!(pop),
                Enqueue(x) => run!(enqueue, x),
                Dequeue => run!(dequeue),
                Prepend(x) => run!(prepend, x),
                Erase(x) => run!(erase, x),
                _ => unreachable!(),
            };
            model.check(&trace.cells, 1);
        }
    });
}

#[test]
fn g02_g04_tree_children_and_successor() {
    for_managers!(3, |M| {
        for &(values, op) in TREES {
            let (model, initial, expected) = prepare(Kind::Tree, M::SCHEME, values, op);
            let trace = match op {
                Insert(x) => pool_case!(
                    structures::insert,
                    M,
                    3,
                    2,
                    18,
                    18,
                    initial,
                    1,
                    0,
                    [x],
                    expected
                ),
                Remove(x) => pool_case!(
                    structures::remove,
                    M,
                    3,
                    2,
                    18,
                    18,
                    initial,
                    1,
                    0,
                    [x],
                    expected
                ),
                _ => unreachable!(),
            };
            model.check(&trace.cells, 1);
        }
    });
}

// Keep a nonempty structure so allocation can fail on a subsequent
// root/tail read. Removal runs out of read slots on the free head/word.
#[test]
fn g02_g04_structure_capacity_after_buffered_writes() {
    macro_rules! limits {
        ($m:ty, $tx:ident, $len:literal, $d:literal, $r:literal, $values:expr, $args:tt) => {{
            let initial = $values;
            let write = pool_case!(
                structures::$tx,
                $m,
                $len,
                $d,
                18,
                2,
                initial,
                1,
                1,
                $args,
                Err(Fault::WriteFull)
            );
            assert_eq!(write.attempts[0].writes.len(), 2);
            let read = pool_case!(
                structures::$tx,
                $m,
                $len,
                $d,
                $r,
                18,
                initial,
                1,
                1,
                $args,
                Err(Fault::ReadFull)
            );
            assert!(!read.attempts[0].writes.is_empty());
        }};
    }
    for_managers!(4, |M| {
        let image = |kind, values: &[u32]| Model::seeded(kind, M::SCHEME, values).cells::<20>(1);
        limits!(M, push, 4, 1, 3, image(Kind::Stack, &[1]), [2]);
        limits!(M, enqueue, 4, 1, 3, image(Kind::Queue, &[1]), [2]);
        limits!(M, prepend, 4, 1, 3, image(Kind::List, &[1]), [2]);
        limits!(M, pop, 4, 1, 5, image(Kind::Stack, &[1, 2]), []);
        limits!(M, dequeue, 4, 1, 5, image(Kind::Queue, &[1, 2]), []);
        limits!(M, erase, 4, 1, 8, image(Kind::List, &[1, 2, 3]), [2]);
    });
    for_managers!(3, |M| {
        let full = Model::seeded(Kind::Tree, M::SCHEME, &[5, 2, 8]).cells::<20>(1);
        limits!(M, remove, 3, 2, 8, full, [5]);
        // Insert checks the search path before allocation, then reads only
        // its own pending node and the previously read parent state.
        let one = Model::seeded(Kind::Tree, M::SCHEME, &[5]).cells::<20>(1);
        let trace = pool_case!(
            structures::insert,
            M,
            3,
            2,
            18,
            2,
            one,
            1,
            1,
            [2],
            Err(Fault::WriteFull)
        );
        assert_eq!(trace.attempts[0].writes.len(), 2);
        pool_case!(
            structures::insert,
            M,
            3,
            2,
            3,
            18,
            one,
            1,
            1,
            [2],
            Err(Fault::ReadFull)
        );
    });
}
