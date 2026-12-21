use super::*;
use stm_workloads::nodes;

// The logical list owns an ordered set of distinct node numbers. Rebuild
// all links from that order, including zero links on the detached nodes.
fn layout(values: &[u32; 32], order: &[usize]) -> [u32; 65] {
    let mut cells = [0; 65];
    for (i, &value) in values.iter().enumerate() {
        cells[2 * i + 1] = value;
    }
    let mut predecessor = 0;
    for &i in order {
        cells[predecessor] = (i + 1) as u32;
        predecessor = 2 * i + 2;
    }
    cells
}

fn lists<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = nodes::Context::<Inspect<B>, 17, 3>::new();
    for seed in 1..=100 {
        let mut random = Samples(seed);
        let mut counts = [0; 6];
        for i in 0..1000 {
            let values = std::array::from_fn(|_| random.next() % 100);
            let mut order: Vec<_> = (0..32).collect();
            let n = (random.next() % 13) as usize;
            for j in 0..n {
                let other = j + random.next() as usize % (32 - j);
                order.swap(j, other);
            }
            order.truncate(n);
            let db = nodes::Stm::<Inspect<B>, _>::with_typed_arena_initial::<32, nodes::ListNode>(
                0,
                layout(&values, &order),
            )
            .unwrap();
            let arena = || db.typed_arena().unwrap();
            let mut verify = |report, expected, order: &[usize], kind: usize| {
                assert_eq!(
                    report,
                    single(expected),
                    "{} seed={seed} i={i} op={kind}",
                    B::ID
                );
                assert_eq!(
                    Inspect::<B>::snapshot(),
                    layout(&values, order),
                    "{} seed={seed} i={i} op={kind}",
                    B::ID
                );
                counts[kind * 2 + usize::from(expected.is_ok())] += 1;
            };
            let swap = if n < 2 {
                Err(Error::WouldBlock)
            } else {
                order.swap(0, 1);
                Ok(1)
            };
            verify(
                nodes::swap_front::bind(&db, arena())
                    .unwrap()
                    .run(&mut cx, policy),
                swap,
                &order,
                0,
            );
            let key = if n == 0 || random.next() & 1 == 0 {
                random.next() % 100
            } else {
                values[order[random.next() as usize % n]]
            };
            let found = if order.iter().take(8).any(|&id| values[id] == key) {
                Ok(1)
            } else if n <= 8 {
                Ok(0)
            } else {
                Err(Error::Aborted(3))
            };
            verify(
                nodes::contains8::bind(&db, arena(), key)
                    .unwrap()
                    .run(&mut cx, policy),
                found,
                &order,
                1,
            );
            let removed = if order.is_empty() {
                Err(Error::WouldBlock)
            } else {
                Ok(values[order.remove(0)])
            };
            verify(
                nodes::pop_front::bind(&db, arena())
                    .unwrap()
                    .run(&mut cx, policy),
                removed,
                &order,
                2,
            );
            assert_eq!(db.into_values(), layout(&values, &order));
        }
        assert!(
            counts.iter().all(|&n| n > 0),
            "seed={seed} counts={counts:?}"
        );
    }
}

fn trees<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = nodes::Context::<Inspect<B>, 2, 0>::new();
    for seed in 1..=100 {
        let mut random = Samples(seed);
        for i in 0..1000 {
            let mut cells = [1; 10];
            let values: [u32; 3] = std::array::from_fn(|_| random.next());
            let links: [[u32; 2]; 3] =
                std::array::from_fn(|_| [random.next() % 4, random.next() % 4]);
            for (j, node) in cells[1..].as_chunks_mut::<3>().0.iter_mut().enumerate() {
                node[0] = values[j];
                node[1..].copy_from_slice(&links[j]);
            }
            let index = random.next() % 4;
            let side = random.next() % 2;
            let expected = links
                .get(index as usize)
                .and_then(|pair| pair[side as usize].checked_sub(1))
                .and_then(|child| values.get(child as usize).copied())
                .ok_or(Error::OutOfBounds);
            let db = nodes::Stm::<Inspect<B>, _>::with_typed_arena_initial::<3, nodes::TreeNode>(
                0, cells,
            )
            .unwrap();
            let report = nodes::child::bind(&db, db.typed_arena().unwrap(), index, side)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(report, single(expected), "{} seed={seed} i={i}", B::ID);
            assert_eq!(Inspect::<B>::snapshot(), cells);
            assert_eq!(db.into_values(), cells);
        }
    }
}

#[test]
fn c09_detach_search_and_swap() {
    lists::<GlobalLock>();
    lists::<Tl2>();
    lists::<Norec>();
}

#[test]
fn c09_indexed_left_and_right_children() {
    trees::<GlobalLock>();
    trees::<Tl2>();
    trees::<Norec>();
}

fn edit<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = nodes::Context::<Inspect<B>, 3, 3>::new();
    for seed in 1..=100 {
        let mut random = Samples(seed);
        let mut cells = [0, 11, 0, 0, 22, 0, 0, 33, 0, 0];
        let db =
            nodes::Stm::<Inspect<B>, _>::with_typed_arena_initial::<3, nodes::TreeNode>(0, cells)
                .unwrap();
        for i in 0..1000 {
            let index = random.next() % 3;
            let link = 3 * (index as usize + 1);
            // Refresh source values to prevent propagation from making all
            // nodes indistinguishable. Otherwise update the right link.
            let (alias, code) = if i % 4 == 0 {
                (link - 2, random.next())
            } else {
                (link, random.next() % 5)
            };
            let mut copy = cells;
            copy[0] = index + 1;
            copy[alias] = code;
            let result = match copy[link] {
                0 => Ok(0),
                child @ 1..=3 => {
                    let value = copy[link - 2];
                    copy[3 * child as usize - 2] = value;
                    Ok(value)
                }
                _ => Err(Error::OutOfBounds),
            };
            if result.is_ok() {
                cells = copy;
            }
            let report = nodes::edit::bind(
                &db,
                db.typed_arena().unwrap(),
                if alias == link { 2 } else { 0 },
                index,
                code,
            )
            .unwrap()
            .run(&mut cx, policy);
            assert_eq!(report, single(result), "{} seed={seed} i={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                cells,
                "{} seed={seed} i={i}",
                B::ID
            );
        }
        assert_eq!(db.into_values(), cells);
    }
}

#[test]
fn c09_named_link_and_scalar_updates() {
    edit::<GlobalLock>();
    edit::<Tl2>();
    edit::<Norec>();
}
