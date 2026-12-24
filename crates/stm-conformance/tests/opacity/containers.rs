//! A linked-leaf range read overlaps a split or merge. Stop at each possible
//! completed SPI read, including reads that the transaction later discards.
use super::{Backend, Event, Gate, Observed, Policy, history, thread};
use stm::containers::{Context, Failure};
use stm_backends::*;
mod fixture {
    use stm_fixtures as stm;
    include!("../../../stm-workloads/src/dispatch.rs");
}
use fixture::dispatch as d;

fn check<B: Backend>(split: bool) {
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let n = if split { 10 } else { 11 };
    let setup = || {
        let db = d::Stm::<Observed<B>>::new();
        let mut cx = Context::<_, 192, 192>::new();
        for k in 0..n {
            let r = d::put::bind(&db, k, k).unwrap().run(
                &mut cx,
                Policy::max_attempts(4)
                    .unwrap()
                    .with_instruction_budget(u32::MAX),
            );
            assert_eq!(r.result, Ok(true));
        }
        (db, cx)
    };
    let initial = setup().0.into_values();
    let mut completed = false;
    for pause in 1..=d::scan::READ_BOUND + 1 {
        let (db, mut reader) = setup();
        let mut writer = Context::<_, 192, 192>::new();
        let mut trace = Vec::new();
        let (before, after) = thread::scope(|scope| {
            let (a, port) = Gate::new();
            let read = scope
                .spawn(|| port.run(|| d::scan::bind(&db, 0, 12).unwrap().run(&mut reader, policy)));
            let mut count = 0;
            loop {
                let event = a.next();
                trace.push((0, event));
                if event.terminal() {
                    completed = true;
                    break;
                }
                count += u32::from(matches!(event, Event::ReadOut(Ok(_))));
                if count == pause {
                    break;
                }
            }
            let (b, port) = Gate::new();
            let update = scope.spawn(|| {
                port.run(|| {
                    if split {
                        d::put::bind(&db, n, n)
                            .unwrap()
                            .run(&mut writer, policy)
                            .result
                            .map(u32::from)
                    } else {
                        d::erase::bind(&db, 0)
                            .unwrap()
                            .run(&mut writer, policy)
                            .result
                    }
                })
            });
            trace.extend(b.batch(usize::MAX).into_iter().map(|e| (1, e)));
            if !completed {
                trace.extend(a.batch(usize::MAX).into_iter().map(|e| (0, e)));
            }
            (read.join().unwrap().result, update.join().unwrap())
        });
        match before {
            Ok(count) => {
                assert!(count == n || (after.is_ok() && count == if split { n + 1 } else { n - 1 }))
            }
            Err(Failure::RetryLimit { .. }) => {}
            err => panic!("unexpected scan outcome {err:?}"),
        }
        assert!(after.is_ok() || matches!(after, Err(Failure::RetryLimit { .. })));
        assert_eq!(
            history::failure(initial, &trace, Some(db.into_values())),
            None,
            "{} pause={pause} split={split}",
            B::ID
        );
        if completed {
            break;
        }
    }
    assert!(completed);
}
#[test]
fn range_and_rebalance_prefixes() {
    for split in [true, false] {
        check::<GlobalLock>(split);
        check::<Tl2>(split);
        check::<Norec>(split);
        check::<Dctl>(split);
        check::<Dcotl>(split);
        check::<TwoPlsf>(split);
        check::<Multiverse>(split);
        #[cfg(feature = "version32")]
        {
            check::<stm_backends::v32::Tl2>(split);
            check::<stm_backends::v32::Norec>(split);
            check::<stm_backends::v32::Dctl>(split);
            check::<stm_backends::v32::Dcotl>(split);
            check::<stm_backends::v32::TwoPlsf>(split);
            check::<stm_backends::v32::Multiverse>(split);
        }
    }
}

stm_fixtures::stm_module! {
    pub mod edges {
        pub store { q:RingQueue<u32,1>, pool:Pool<1, ContainerNode>, a:List<u32>, b:List<u32> }
        pub transaction put(v:u32)->u32{q.push_back(v);v}
        pub transaction take()->u32{q.pop_front()}
        pub transaction append(v:u32)->u32{a.push_back(v);v}
        pub transaction other(v:u32)->u32{b.push_back(v);v}
        pub transaction unlink()->u32{a.pop_front()}
        pub transaction reuse()->u32{let v=a.pop_front();a.push_back(v+1);v}
        pub transaction observe()->u32{let x=a.peek_front();let y=a.peek_front();if x!=y {abort(9);} x}
    }
}
#[derive(Debug, Clone, Copy)]
enum Race {
    Empty,
    Full,
    Head,
    Last,
    Reuse,
}
fn edges<B: Backend>(race: Race) {
    use Race::*;
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let setup = || {
        let db = edges::Stm::<Observed<B>>::new();
        let mut cx = Context::<_, 32, 32>::new();
        match race {
            Full => assert_eq!(
                edges::put::bind(&db, 1)
                    .unwrap()
                    .run(&mut cx, policy)
                    .result,
                Ok(1)
            ),
            Head | Reuse => assert_eq!(
                edges::append::bind(&db, 1)
                    .unwrap()
                    .run(&mut cx, policy)
                    .result,
                Ok(1)
            ),
            _ => {}
        }
        (db, cx)
    };
    let initial = setup().0.into_values();
    for pause in 1..=128 {
        let (db, mut left) = setup();
        let mut right = Context::<_, 32, 32>::new();
        let mut trace = vec![];
        let mut finished = false;
        let results = thread::scope(|scope| {
            let (a, pa) = Gate::new();
            let first = scope.spawn(|| {
                pa.run(|| match race {
                    Empty => edges::take::bind(&db).unwrap().run(&mut left, policy),
                    Full => edges::put::bind(&db, 2).unwrap().run(&mut left, policy),
                    Head => edges::unlink::bind(&db).unwrap().run(&mut left, policy),
                    Last => edges::append::bind(&db, 1).unwrap().run(&mut left, policy),
                    Reuse => edges::observe::bind(&db).unwrap().run(&mut left, policy),
                })
            });
            let mut count = 0;
            loop {
                let e = a.next();
                trace.push((0, e));
                if e.terminal() {
                    finished = true;
                    break;
                }
                count += usize::from(matches!(e, Event::ReadOut(Ok(_)) | Event::Wrote(Ok(()))));
                if count == pause {
                    break;
                }
            }
            let (b, pb) = Gate::new();
            let second = scope.spawn(|| {
                pb.run(|| match race {
                    Empty => edges::put::bind(&db, 1).unwrap().run(&mut right, policy),
                    Full => edges::take::bind(&db).unwrap().run(&mut right, policy),
                    Head => edges::unlink::bind(&db).unwrap().run(&mut right, policy),
                    Last => edges::other::bind(&db, 2).unwrap().run(&mut right, policy),
                    Reuse => edges::reuse::bind(&db).unwrap().run(&mut right, policy),
                })
            });
            trace.extend(b.batch(usize::MAX).into_iter().map(|e| (1, e)));
            if !finished {
                trace.extend(a.batch(usize::MAX).into_iter().map(|e| (0, e)));
            }
            [first.join().unwrap().result, second.join().unwrap().result]
        });
        for result in results {
            match result {
                Ok(1 | 2) | Err(Failure::RetryLimit { .. }) => {}
                Err(Failure::Empty) if matches!(race, Empty | Head) => {}
                Err(Failure::Full) if matches!(race, Full) => {}
                Err(Failure::PoolExhausted) if matches!(race, Last) => {}
                _ => panic!("{race:?} {result:?}"),
            }
        }
        if matches!(race, Last | Head) {
            assert!(results.iter().filter(|v| v.is_ok()).count() <= 1);
        }
        assert_eq!(
            history::failure(initial, &trace, Some(db.into_values())),
            None,
            "{} {race:?} pause={pause}",
            B::ID
        );
        if finished {
            return;
        }
    }
    panic!("unreached terminal {race:?}");
}
#[test]
fn boundaries_and_reuse() {
    for race in [Race::Empty, Race::Full, Race::Last, Race::Head, Race::Reuse] {
        edges::<GlobalLock>(race);
        edges::<Tl2>(race);
        edges::<Norec>(race);
        edges::<Dctl>(race);
        edges::<Dcotl>(race);
        edges::<TwoPlsf>(race);
        edges::<Multiverse>(race);
        #[cfg(feature = "version32")]
        {
            edges::<stm_backends::v32::Tl2>(race);
            edges::<stm_backends::v32::Norec>(race);
            edges::<stm_backends::v32::Dctl>(race);
            edges::<stm_backends::v32::Dcotl>(race);
            edges::<stm_backends::v32::TwoPlsf>(race);
            edges::<stm_backends::v32::Multiverse>(race);
        }
    }
}
