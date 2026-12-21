use super::*;
use crate::pool_oracle::{Allocator, Request::*, Stack, Strategy, for_managers};
use stm_workloads::pools;

fn one<B: Backend>() {
    for_managers!(1, |M| {
        let policy = Policy::max_attempts(3).unwrap();
        let mut cx = pools::Context::<Inspect<B>, 6, 6>::new();
        for seed in 1..=100 {
            let mut random = Samples(seed);
            let db = pools::Stm::<Inspect<B>, 8>::with_typed_pool::<1, pools::Node, M>(1).unwrap();
            let mut model = Stack::<1>::new(M::SCHEME);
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
                    let expected = model.apply_for(worker, op);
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
    });
}

fn four<B: Backend>() {
    for_managers!(4, |M| {
        let policy = Policy::max_attempts(3).unwrap();
        let mut cx = pools::Context::<Inspect<B>, 18, 18>::new();
        for seed in 1..=100 {
            let mut random = Samples(seed);
            let db = pools::Stm::<Inspect<B>, 20>::with_typed_pool::<4, pools::Node, M>(1).unwrap();
            let mut model = Stack::<4>::new(M::SCHEME);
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
                let expected = model.apply_for(worker, op);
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
    });
}

#[test]
fn c09_one_node_reuse_and_rollback() {
    one::<GlobalLock>();
    one::<Tl2>();
    one::<Norec>();
    #[cfg(feature = "version64")]
    {
        one::<stm_backends::Tl2Wide>();
        one::<stm_backends::NorecWide>();
    }
}

#[test]
fn c09_four_node_free_order_and_generations() {
    four::<GlobalLock>();
    four::<Tl2>();
    four::<Norec>();
    #[cfg(feature = "version64")]
    {
        four::<stm_backends::Tl2Wide>();
        four::<stm_backends::NorecWide>();
    }
}

// Exercise the tail, two links and disjoint ordinary handles on one store.
// Each batch starts empty because mixed deliberately makes a self-link and
// clear tests reinitialization of both links on that one node.
fn mixed<B: Backend>() {
    use stm_workloads::layout;
    let policy = Policy::max_attempts(3).unwrap();
    for_managers!(2, |M| {
        let mut cx = layout::Context::<Inspect<B>, 18, 18>::new();
        for seed in 1..=100 {
            let mut random = Samples(seed);
            for i in 0..1000 {
                let db = layout::Stm::<Inspect<B>, 18>::with_typed_pool::<2, layout::Node, M>(3)
                    .unwrap();
                let worker = random.next() as usize;
                let x = match i % 5 {
                    0 => u32::MAX,
                    1 => random.next() / 2,
                    _ => random.next(),
                };
                let mut model = Allocator::<2, 2>::new(M::SCHEME);
                let mut cells = model.cells::<18>(3, 0, 0);
                let actual = layout::mixed::bind(
                    &db,
                    db.pool_for_worker(worker).unwrap(),
                    db.array(0).unwrap(),
                    db.tvar(15).unwrap(),
                    x,
                )
                .unwrap()
                .run(&mut cx, policy);
                let mut allocated = None;
                let expected = x.checked_add(1).ok_or(Error::Arithmetic).map(|y| {
                    let i = model.allocate(worker).unwrap();
                    allocated = Some(i);
                    model.values[i] = x;
                    let code = model.code(i);
                    model.links[i][1] = code;
                    cells = model.cells(3, 0, code);
                    cells[2] = x;
                    cells[15] = y;
                    x
                });
                assert_eq!(actual, single(expected), "{} seed={seed} i={i}", B::ID);
                assert_eq!(Inspect::<B>::snapshot(), cells);
                let report = layout::regular::bind(&db, db.array(0).unwrap(), db.tvar(15).unwrap())
                    .unwrap()
                    .run(&mut cx, policy);
                assert_eq!(
                    report,
                    single(cells[2].checked_add(cells[15]).ok_or(Error::Arithmetic))
                );
                assert_eq!(Inspect::<B>::snapshot(), cells);
                let reset = layout::clear::bind(&db, db.pool_for_worker(worker).unwrap())
                    .unwrap()
                    .run(&mut cx, policy);
                let expected = if let Some(i) = allocated {
                    model.release(i);
                    let next = model.allocate(worker).unwrap();
                    cells = model.cells(3, model.code(next), 0);
                    cells[2] = x;
                    cells[15] = x + 1;
                    Ok(0)
                } else {
                    Err(Error::InvalidRef)
                };
                assert_eq!(reset, single(expected), "{} seed={seed} i={i}", B::ID);
                let actual = Inspect::<B>::snapshot();
                assert_eq!(actual, cells);
                model.audit(&actual, 3);
                assert_eq!(db.into_values(), cells);
            }
        }
    });
}

#[test]
fn c09_layout_with_both_links_and_sibling_regions() {
    mixed::<GlobalLock>();
    mixed::<Tl2>();
    mixed::<Norec>();
    #[cfg(feature = "version64")]
    {
        mixed::<stm_backends::Tl2Wide>();
        mixed::<stm_backends::NorecWide>();
    }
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

#[test]
fn physical_audit_rejects_incorrect_leaf_summary_and_padding() {
    use crate::pool_oracle::Scheme;
    let mut model = Stack::<1025>::new(Scheme::Hierarchy);
    for _ in 0..1024 {
        model.apply(Put(0)).unwrap();
    }
    const H: usize = 2 + 3 * 1025;
    let cells = model.cells::<{ H + 36 }>(0);
    assert_eq!(&cells[H + 32..], &[1, 0, 1, 2]);
    model.check(&cells, 0);
    for (word, bit) in [
        (0, 2),
        (32, 0),
        (32, 1),
        (33, 31),
        (34, 0),
        (34, 1),
        (35, 1),
        (35, 2),
    ] {
        let mut corrupted = cells;
        corrupted[H + word] ^= 1 << bit;
        assert!(
            std::panic::catch_unwind(|| model.check(&corrupted, 0)).is_err(),
            "word={word} bit={bit}"
        );
    }
}

#[test]
fn audit_rejects_nodes_returned_to_the_wrong_list() {
    use stm::WorkerFreeList;
    let model = Stack::<8>::new(WorkerFreeList::<3>::SCHEME);
    let mut cells = model.cells::<29>(0);
    model.check(&cells, 0);
    cells.swap(26, 27);
    assert!(std::panic::catch_unwind(|| model.check(&cells, 0)).is_err());
    cells.swap(26, 27);
    // Swapping the next links preserves every free node exactly once,
    // while violating both partitions.
    cells.swap(4, 7);
    assert!(std::panic::catch_unwind(|| model.check(&cells, 0)).is_err());
}
