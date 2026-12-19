use super::*;
use crate::structure_oracle::{CHAINS, Kind, Model, Op::*, TREES};
use stm_workloads::structures;

fn cut_writes<B: Backend>() {
    for_managers!(4, |M| {
        for &(kind, values, op) in CHAINS {
            let mut model = Model::seeded(kind, M::SCHEME, values);
            let before = model.cells::<18>(0);
            let Ok(result) = model.apply(0, op) else {
                continue;
            };
            let after = model.cells(0);
            if after == before {
                assert!(matches!(op, Erase(_)) && result == 0);
                continue;
            }
            macro_rules! cut {
                ($tx:ident $(, $arg:expr)?) => {
                    boundaries!(B, M, structures::$tx, 4, 1, 0, [$($arg)?], before, after, result)
                };
            }
            match op {
                Push(x) => cut!(push, x),
                Pop => cut!(pop),
                Enqueue(x) => cut!(enqueue, x),
                Dequeue => cut!(dequeue),
                Prepend(x) => cut!(prepend, x),
                Erase(x) => cut!(erase, x),
                _ => unreachable!(),
            }
        }
    });
    for_managers!(3, |M| {
        for &(values, op) in TREES {
            let mut model = Model::seeded(Kind::Tree, M::SCHEME, values);
            let before = model.cells::<18>(0);
            if model.apply(0, op) != Ok(1) {
                continue;
            }
            let after = model.cells(0);
            match op {
                Insert(x) => boundaries!(B, M, structures::insert, 3, 2, 0, [x], before, after, 1),
                Remove(x) => boundaries!(B, M, structures::remove, 3, 2, 0, [x], before, after, 1),
                _ => unreachable!(),
            }
        }
    });
}

#[test]
fn interrupt_every_buffered_structure_write_and_reuse_scratch() {
    cut_writes::<GlobalLock>();
    cut_writes::<Tl2>();
    cut_writes::<Norec>();
}

fn small<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    macro_rules! capacity {
        ($manager:ty, $len:literal, $links:literal, $kind:ident, $values:expr,
         $tx:ident, [$($arg:expr),*], $op:expr, $r:literal, $probe:ident) => {{
            let mut model = Model::seeded(Kind::$kind, <$manager>::SCHEME, $values);
            let before = model.cells::<18>(0);
            let db = from_snapshot(before, || {
                structures::Stm::<Fixture<Inspect<B>>, 18>::with_pool::<$len, $links, $manager>(0)
                    .unwrap()
            });
            let call = || structures::$tx::bind(&db, db.pool_for_worker(1).unwrap(), $($arg),*).unwrap();
            let mut read = structures::Context::<_, $r, 18>::new();
            let mut write = structures::Context::<_, 18, 2>::new();
            assert_eq!(call().run(&mut read, policy), once(Err(Error::ReadFull)));
            assert_eq!(Inspect::<B>::snapshot(), before);
            assert_eq!(call().run(&mut write, policy), once(Err(Error::WriteFull)));
            assert_eq!(Inspect::<B>::snapshot(), before);
            let expected = model.apply(1, $op).unwrap();
            let mut adequate = structures::Context::<_, 18, 18>::new();
            assert_eq!(call().run(&mut adequate, policy), once(Ok(expected)));
            model.check::<18>(&db.into_values(), 0);

            // Both small scratch spaces can commit a search on an empty
            // list/tree. The backend and concrete store type are unchanged.
            let empty = Model::seeded(Kind::$kind, <$manager>::SCHEME, &[]).cells::<18>(0);
            let fresh = from_snapshot(empty, || {
                structures::Stm::<Fixture<Inspect<B>>, 18>::with_pool::<$len, $links, $manager>(0)
                    .unwrap()
            });
            let probe = || structures::$probe::bind(&fresh, fresh.pool_for_worker(1).unwrap(), 7)
                .unwrap();
            assert_eq!(probe().run(&mut read, policy), once(Ok(0)));
            assert_eq!(probe().run(&mut write, policy), once(Ok(0)));
            assert_eq!(fresh.into_values(), empty);
        }};
    }
    for_managers!(4, |M| {
        capacity!(M, 4, 1, Stack, &[1], push, [2], Push(2), 3, erase);
        capacity!(M, 4, 1, Queue, &[1], enqueue, [2], Enqueue(2), 3, erase);
        capacity!(M, 4, 1, List, &[1], prepend, [2], Prepend(2), 3, erase);
        capacity!(M, 4, 1, Stack, &[1, 2], pop, [], Pop, 5, erase);
        capacity!(M, 4, 1, Queue, &[1, 2], dequeue, [], Dequeue, 5, erase);
        capacity!(M, 4, 1, List, &[1, 2, 3], erase, [2], Erase(2), 8, erase);
    });
    for_managers!(3, |M| {
        capacity!(M, 3, 2, Tree, &[5], insert, [2], Insert(2), 3, remove);
        capacity!(M, 3, 2, Tree, &[5, 2, 8], remove, [5], Remove(5), 8, remove);
    });
}

#[test]
fn real_read_and_write_limits_preserve_all_structures() {
    small::<GlobalLock>();
    small::<Tl2>();
    small::<Norec>();
}
