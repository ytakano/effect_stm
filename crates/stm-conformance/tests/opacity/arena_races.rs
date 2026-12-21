use super::*;
use stm_workloads::nodes;

fn initial() -> [u32; 65] {
    let mut cells = [0; 65];
    cells[..5].copy_from_slice(&[1, 10, 2, 20, 0]);
    cells
}

// Stop after observing the old root and its value, just before following
// its link. Removing the head clears that very link.
fn partway<B: Backend>(exclusive: bool) {
    let db =
        nodes::Stm::<Observed<B>, _>::with_typed_arena_initial::<32, nodes::ListNode>(0, initial())
            .unwrap();
    let mut cx = nodes::Context::<_, 17, 2>::new();
    let policy = Policy::max_attempts(2).unwrap();
    let (search, pop) = thread::scope(|scope| {
        let (gate, port) = Gate::new();
        let reader = scope.spawn(|| {
            port.run(|| {
                nodes::contains8::bind(&db, db.typed_arena().unwrap(), 20)
                    .unwrap()
                    .run(&mut cx, policy)
            })
        });
        let mut seen = Vec::new();
        loop {
            match gate.next() {
                Event::Read(2) => break,
                Event::ReadOut(Ok(x)) => seen.push(x),
                e => assert!(!e.terminal(), "early end of search: {e:?}"),
            }
        }
        assert_eq!(seen, [1, 10]);
        let pop = nodes::pop_front::bind(&db, db.typed_arena().unwrap())
            .unwrap()
            .run(&mut nodes::Context::<_, 3, 2>::new(), policy);
        drop(gate);
        (reader.join().unwrap(), pop)
    });
    assert_eq!(
        search,
        Report {
            result: Ok(1),
            attempts: if exclusive { 1 } else { 2 },
            conflicts: u32::from(!exclusive)
        }
    );
    let mut cells = initial();
    if exclusive {
        assert_eq!(
            pop,
            Report {
                result: Err(Error::RetryLimit {
                    last: ConflictReason::Begin
                }),
                attempts: 2,
                conflicts: 2
            }
        );
    } else {
        assert_eq!(
            pop,
            Report {
                result: Ok(10),
                attempts: 1,
                conflicts: 0
            }
        );
        cells[0] = 2;
        cells[2] = 0;
    }
    let next = nodes::pop_front::bind(&db, db.typed_arena().unwrap())
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!(
        next,
        Report {
            result: Ok(if exclusive { 10 } else { 20 }),
            attempts: 1,
            conflicts: 0
        }
    );
    let link = cells[0] as usize * 2;
    cells[0] = cells[link];
    cells[link] = 0;
    assert_eq!(db.into_values(), cells);
}

#[test]
fn replacement_during_search() {
    partway::<Global<Recorder>>(true);
    partway::<ModelTl2<Recorder>>(false);
    partway::<ModelNorec<Recorder>>(false);
}

fn concurrent<B: Backend>() {
    let db =
        nodes::Stm::<B, _>::with_typed_arena_initial::<32, nodes::ListNode>(0, initial()).unwrap();
    let start = std::sync::Barrier::new(2);
    let policy = Policy::max_attempts(3).unwrap();
    let swaps = thread::scope(|s| {
        let writer = s.spawn(|| {
            let mut cx = nodes::Context::<_, 3, 3>::new();
            let mut count = 0;
            start.wait();
            for _ in 0..5000 {
                let op = nodes::swap_front::bind(&db, db.typed_arena().unwrap()).unwrap();
                match op.run(&mut cx, policy).result {
                    Ok(1) => count += 1,
                    Err(Error::RetryLimit { .. }) => (),
                    other => panic!("unexpected swap {other:?}"),
                }
            }
            count
        });
        let mut cx = nodes::Context::<_, 17, 0>::new();
        start.wait();
        for _ in 0..5000 {
            let op = nodes::contains8::bind(&db, db.typed_arena().unwrap(), 20).unwrap();
            assert!(matches!(
                op.run(&mut cx, policy).result,
                Ok(1) | Err(Error::RetryLimit { .. })
            ));
        }
        writer.join().unwrap()
    });
    let mut expected = initial();
    if swaps % 2 == 1 {
        expected[..5].copy_from_slice(&[2, 10, 0, 20, 1]);
    }
    assert_eq!(db.into_values(), expected);
}

#[test]
fn search_and_reorder_without_a_shared_log() {
    concurrent::<GlobalLock>();
    concurrent::<Tl2>();
    concurrent::<Norec>();
}
