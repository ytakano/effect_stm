use super::*;
use crate::pool_oracle::for_managers;
use stm_workloads::pools;

// The first reader has the old encoded root, but has not yet looked up the
// generation in the state cell. A validated retry must start at the new root.
fn replace_after_root<B: Backend>(exclusive: bool) {
    for_managers!(1, |M| {
        let db = pools::Stm::<Observed<B>, 6>::with_pool::<1, 1, M>(0).unwrap();
        let policy = Policy::max_attempts(2).unwrap();
        let mut cx = pools::Context::<_, 6, 6>::new();
        let p = || db.pool_for_worker(0).unwrap();
        assert_eq!(
            pools::put::bind(&db, p(), 37)
                .unwrap()
                .run(&mut cx, policy)
                .result,
            Ok(1)
        );
        let (reader, writer) = thread::scope(|scope| {
            let (gate, port) = Gate::new();
            let worker = scope
                .spawn(|| port.run(|| pools::peek::bind(&db, p()).unwrap().run(&mut cx, policy)));
            let mut observed = Vec::new();
            loop {
                match gate.next() {
                    Event::Read(2) => break,
                    Event::ReadOut(Ok(x)) => observed.push(x),
                    event => assert!(!event.terminal(), "generation lookup missing"),
                }
            }
            assert_eq!(observed, [3]);
            let writer = pools::cycle::bind(&db, db.pool_for_worker(1).unwrap(), 0)
                .unwrap()
                .run(&mut pools::Context::<_, 6, 6>::new(), policy);
            drop(gate);
            (worker.join().unwrap(), writer)
        });
        let (value, generation) = if exclusive { (37, 1) } else { (0, 2) };
        assert_eq!(
            reader,
            Report {
                result: Ok(value),
                attempts: if exclusive { 1 } else { 2 },
                conflicts: u32::from(!exclusive)
            }
        );
        if exclusive {
            assert_eq!(
                writer,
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
                writer,
                Report {
                    result: Ok(0),
                    attempts: 1,
                    conflicts: 0
                }
            );
        }
        let take = pools::take::bind(&db, p()).unwrap().run(&mut cx, policy);
        assert_eq!(
            take,
            Report {
                result: Ok(value),
                attempts: 1,
                conflicts: 0
            }
        );
        assert_eq!(db.into_values(), [0, 0, 2 * generation, value, 0, 1]);
    });
}

#[test]
fn free_and_reallocate_before_the_state_read() {
    replace_after_root::<Global<Recorder>>(true);
    replace_after_root::<ModelTl2<Recorder>>(false);
    replace_after_root::<ModelNorec<Recorder>>(false);
}

// A worker records completed operations locally. No observer, controller or
// shared log participates in either transaction.
fn reuse<B: Backend>() {
    for_managers!(1, |M| {
        let db = pools::Stm::<B, 6>::with_pool::<1, 1, M>(0).unwrap();
        let start = std::sync::Barrier::new(2);
        let policy = Policy::max_attempts(3).unwrap();
        let run = |id: usize| {
            let mut cx = pools::Context::<_, 6, 6>::new();
            let mut sent = Vec::new();
            let mut received = Vec::new();
            let handle = || db.pool_for_worker(id).unwrap();
            start.wait();
            for j in 1..=2500 {
                let x = id as u32 * 2500 + j;
                match pools::put::bind(&db, handle(), x)
                    .unwrap()
                    .run(&mut cx, policy)
                    .result
                {
                    Ok(1) => sent.push(x),
                    Err(Error::WouldBlock | Error::RetryLimit { .. }) => (),
                    other => panic!("unexpected put {other:?}"),
                }
                match pools::take::bind(&db, handle())
                    .unwrap()
                    .run(&mut cx, policy)
                    .result
                {
                    Ok(value) => received.push(value),
                    Err(Error::WouldBlock | Error::RetryLimit { .. }) => (),
                    other => panic!("unexpected take {other:?}"),
                }
            }
            (sent, received)
        };
        let ((mut sent, mut received), (other, more)) = thread::scope(|s| {
            let worker = s.spawn(|| run(1));
            (run(0), worker.join().unwrap())
        });
        sent.extend(other);
        received.extend(more);
        let [root, tail, status, value, next, head] = db.into_values();
        assert_eq!(tail, 0);
        assert_eq!(status >> 1, sent.len() as u32);
        assert_eq!(next, 0);
        if root == 0 {
            assert_eq!((status & 1, head), (0, 1));
        } else {
            assert_eq!((root, status & 1, head), (status, 1, 0));
            received.push(value);
        }
        sent.sort_unstable();
        received.sort_unstable();
        assert!(!sent.is_empty());
        assert_eq!(sent, received);
    });
}

#[test]
fn unobserved_reuse_preserves_all_committed_values_and_generations() {
    reuse::<GlobalLock>();
    reuse::<Tl2>();
    reuse::<Norec>();
}
