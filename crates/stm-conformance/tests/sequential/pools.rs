use super::*;
use crate::pool_oracle::{Request::*, Stack};
use stm::FreeList;
use stm_workloads::pools;

fn one<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = pools::Context::<Inspect<B>, 6, 6>::new();
    for seed in 1..=100 {
        let mut random = Samples(seed);
        let db = pools::Stm::<Inspect<B>, 8>::with_pool::<1, 1, FreeList>(1).unwrap();
        let mut model = Stack::<1>::empty();
        assert_eq!(Inspect::<B>::snapshot(), model.cells::<8>(1));
        let mut counts = [[0; 2]; 4];
        for i in 0..1000 {
            let mut batch = [Put(random.next()), Take, Peek, Cycle(random.next() % 8)];
            for j in 0..3 {
                let k = j + random.next() as usize % (4 - j);
                batch.swap(j, k);
            }
            for op in batch {
                let worker = random.next() as usize;
                let p = db.pool_for_worker(worker).unwrap();
                let (kind, actual) = match op {
                    Put(v) => (0, pools::put::bind(&db, p, v).unwrap().run(&mut cx, policy)),
                    Take => (1, pools::take::bind(&db, p).unwrap().run(&mut cx, policy)),
                    Peek => (2, pools::peek::bind(&db, p).unwrap().run(&mut cx, policy)),
                    Cycle(m) => (
                        3,
                        pools::cycle::bind(&db, p, m).unwrap().run(&mut cx, policy),
                    ),
                };
                let expected = model.apply(op);
                counts[kind][usize::from(expected.is_ok())] += 1;
                assert_eq!(
                    actual,
                    single(expected),
                    "{} seed={seed} batch={i} {op:?}",
                    B::ID
                );
                let cells = Inspect::<B>::snapshot::<8>();
                assert_eq!(
                    cells,
                    model.cells(1),
                    "{} seed={seed} batch={i} {op:?}",
                    B::ID
                );
                model.check(&cells, 1);
            }
        }
        assert!(
            counts.iter().flatten().all(|&n| n > 0),
            "seed={seed} counts={counts:?}"
        );
        assert_eq!(db.into_values(), model.cells(1));
    }
}

fn four<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = pools::Context::<Inspect<B>, 18, 18>::new();
    for seed in 1..=100 {
        let mut random = Samples(seed);
        let db = pools::Stm::<Inspect<B>, 20>::with_pool::<4, 1, FreeList>(1).unwrap();
        let mut model = Stack::<4>::empty();
        assert_eq!(Inspect::<B>::snapshot(), model.cells::<20>(1));
        let mut remaining = [1000, 1000];
        let mut counts = [[0; 2]; 2];
        for i in 0..2000 {
            let kind = usize::from(random.next() % (2000 - i) >= remaining[0]);
            remaining[kind] -= 1;
            let op = if kind == 0 { Put(random.next()) } else { Take };
            let worker = random.next() as usize;
            let p = db.pool_for_worker(worker).unwrap();
            let actual = match op {
                Put(x) => pools::put4::bind(&db, p, x).unwrap().run(&mut cx, policy),
                Take => pools::take4::bind(&db, p).unwrap().run(&mut cx, policy),
                _ => unreachable!(),
            };
            let expected = model.apply(op);
            counts[kind][usize::from(expected.is_ok())] += 1;
            assert_eq!(
                actual,
                single(expected),
                "{} seed={seed} i={i} {op:?}",
                B::ID
            );
            let cells = Inspect::<B>::snapshot::<20>();
            assert_eq!(cells, model.cells(1), "{} seed={seed} i={i} {op:?}", B::ID);
            model.check(&cells, 1);
        }
        assert_eq!(remaining, [0, 0]);
        assert!(
            counts.iter().flatten().all(|&n| n > 0),
            "seed={seed} counts={counts:?}"
        );
        assert_eq!(db.into_values(), model.cells(1));
    }
}

#[test]
fn c09_one_node_reuse_and_rollback() {
    one::<GlobalLock>();
    one::<Tl2>();
    one::<Norec>();
}

#[test]
fn c09_four_node_free_order_and_generations() {
    four::<GlobalLock>();
    four::<Tl2>();
    four::<Norec>();
}

// Exercise the tail, two links and disjoint ordinary handles on one store.
// Each batch starts empty because mixed deliberately makes a self-link and
// clear tests reinitialization of both links on that one node.
fn mixed<B: Backend>() {
    use stm_workloads::layout;
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = layout::Context::<Inspect<B>, 17, 17>::new();
    for seed in 1..=100 {
        let mut random = Samples(seed);
        for i in 0..1000 {
            let db = layout::Stm::<Inspect<B>, 17>::with_pool::<2, 2, FreeList>(3).unwrap();
            let worker = random.next() as usize;
            let x = match i % 5 {
                0 => u32::MAX,
                1 => random.next() / 2,
                _ => random.next(),
            };
            let mut cells = [0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 1, 0, 0, 0];
            let actual = layout::mixed::bind(
                &db,
                db.pool_for_worker(worker).unwrap(),
                db.array(0).unwrap(),
                db.tvar(14).unwrap(),
                x,
            )
            .unwrap()
            .run(&mut cx, policy);
            let expected = x.checked_add(1).ok_or(Error::Arithmetic).map(|y| {
                cells = [0, 0, x, 0, 5, 3, x, 0, 5, 0, 0, 0, 0, 2, y, 0, 0];
                x
            });
            assert_eq!(actual, single(expected), "{} seed={seed} i={i}", B::ID);
            assert_eq!(Inspect::<B>::snapshot(), cells);
            let report = layout::regular::bind(&db, db.array(0).unwrap(), db.tvar(14).unwrap())
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(
                report,
                single(cells[2].checked_add(cells[14]).ok_or(Error::Arithmetic))
            );
            assert_eq!(Inspect::<B>::snapshot(), cells);
            let reset = layout::clear::bind(&db, db.pool_for_worker(worker).unwrap())
                .unwrap()
                .run(&mut cx, policy);
            let expected = if cells[4] == 0 {
                Err(Error::InvalidRef)
            } else {
                cells[3..9].copy_from_slice(&[9, 0, 5, 0, 0, 0]);
                Ok(0)
            };
            assert_eq!(reset, single(expected), "{} seed={seed} i={i}", B::ID);
            assert_eq!(Inspect::<B>::snapshot(), cells);
            assert_eq!(db.into_values(), cells);
        }
    }
}

#[test]
fn c09_layout_with_both_links_and_sibling_regions() {
    mixed::<GlobalLock>();
    mixed::<Tl2>();
    mixed::<Norec>();
}

#[test]
fn physical_audit_rejects_stale_references_cycles_and_lost_nodes() {
    let mut model = Stack::<4>::empty();
    model.apply(Put(23)).unwrap();
    let cells = model.cells::<15>(0);
    model.check(&cells, 0);
    for (index, bad) in [(0, 17), (0, 0), (4, 9), (7, 2), (14, 1), (14, 0)] {
        let mut changed = cells;
        changed[index] = bad;
        assert!(
            std::panic::catch_unwind(|| model.check(&changed, 0)).is_err(),
            "{changed:?}"
        );
    }
}
