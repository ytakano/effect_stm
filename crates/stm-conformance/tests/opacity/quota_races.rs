use super::*;
use stm_workloads::explicit::quota::{
    Admission::*, Context, Layout, Request, Stm, audited, reserve,
};

const REQUEST: Request = Request {
    bytes: 60,
    own_size: 4,
};

fn change_capacity<B: Backend>(exclusive: bool, strict: bool) {
    let db = Stm::<Observed<B>>::with_layout(Layout::fixed::<u32, 2>([100, 7])).unwrap();
    let mut cx = Context::<_, 2, 2>::new();
    let mut other = Context::<_, 1, 1>::new();
    let policy = Policy::max_attempts(2).unwrap();
    let capacity = || db.values().at(0).unwrap();
    let counter = || db.values().at(1).unwrap();
    let (paused, rival) = thread::scope(|scope| {
        let (gate, port) = Gate::new();
        let worker = scope.spawn(|| {
            port.run(|| {
                audited::bind(&db, capacity(), counter(), REQUEST, strict)
                    .unwrap()
                    .run(&mut cx, policy)
            })
        });
        // Stop at the first commit invocation, before optimistic validation.
        // The capacity write proves the first attempt selected Granted.
        let mut writes = Vec::new();
        let reached_commit = (0..32).any(|_| {
            let event = gate.next();
            assert!(!event.terminal(), "missed commit before {event:?}");
            if let Event::Write(slot, value) = event {
                writes.push((slot, value));
            }
            event == Event::Commit
        });
        assert!(reached_commit);
        assert_eq!(writes, [(1, 8), (0, 36)]);
        let rival = reserve::bind(
            &db,
            capacity(),
            Request {
                bytes: 76,
                own_size: 4,
            },
        )
        .unwrap()
        .run(&mut other, policy);
        drop(gate);
        (worker.join().unwrap(), rival)
    });
    let (left, audits) = if exclusive {
        assert_eq!(
            rival,
            Report {
                result: Err(Error::RetryLimit {
                    last: ConflictReason::Begin
                }),
                attempts: 2,
                conflicts: 2,
            }
        );
        assert_eq!(
            paused,
            Report {
                result: Ok(Granted { remaining: 36 }),
                attempts: 1,
                conflicts: 0,
            }
        );
        (36, 8)
    } else {
        assert_eq!(
            rival,
            Report {
                result: Ok(Granted { remaining: 20 }),
                attempts: 1,
                conflicts: 0,
            }
        );
        assert_eq!(
            paused,
            Report {
                result: if strict {
                    Err(Error::Aborted(7))
                } else {
                    Ok(Insufficient)
                },
                attempts: 2,
                conflicts: 1,
            }
        );
        (20, if strict { 7 } else { 8 })
    };

    // Reuse both contexts immediately, including the one that failed.
    let one = Request {
        bytes: 1,
        own_size: 0,
    };
    let policy = Policy::max_attempts(1).unwrap();
    assert_eq!(
        audited::bind(&db, capacity(), counter(), one, true)
            .unwrap()
            .run(&mut cx, policy)
            .result,
        Ok(Granted {
            remaining: left - 1
        })
    );
    assert_eq!(
        reserve::bind(&db, capacity(), one)
            .unwrap()
            .run(&mut other, policy)
            .result,
        Ok(Granted {
            remaining: left - 2
        })
    );
    assert_eq!(db.into_values(), [left - 2, audits + 1]);
}

#[test]
fn quota_retry_reselects_the_audited_arm() {
    for strict in [false, true] {
        change_capacity::<Global<Recorder>>(true, strict);
        change_capacity::<ModelTl2<Recorder>>(false, strict);
        change_capacity::<ModelNorec<Recorder>>(false, strict);
    }
}

fn compete<B: Backend>() {
    const CAPACITY: u32 = 128;
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([CAPACITY, 0])).unwrap();
    let start = std::sync::Barrier::new(4);
    let policy = Policy::max_attempts(4).unwrap();
    let receipts = thread::scope(|scope| {
        let work = || {
            let mut cx = Context::<_, 2, 2>::new();
            let mut granted = Vec::new();
            let mut rejected = 0;
            let mut exhausted = false;
            start.wait();
            for i in 0..500 {
                let strict = i % 2 == 0;
                let report = audited::bind(
                    &db,
                    db.values().at(0).unwrap(),
                    db.values().at(1).unwrap(),
                    Request {
                        bytes: 1,
                        own_size: 0,
                    },
                    strict,
                )
                .unwrap()
                .run(&mut cx, policy);
                if matches!(report.result, Err(Error::RetryLimit { .. })) {
                    assert_eq!((report.attempts, report.conflicts), (4, 4));
                    continue;
                }
                assert!(report.attempts <= 4);
                assert_eq!(report.attempts, report.conflicts + 1);
                match report.result {
                    Ok(Granted { remaining }) => {
                        assert!(!exhausted);
                        assert!(granted.last().is_none_or(|&last| remaining < last));
                        granted.push(remaining);
                    }
                    Ok(Insufficient) if !strict => {
                        exhausted = true;
                        rejected += 1;
                    }
                    Err(Error::Aborted(7)) if strict => exhausted = true,
                    _ => panic!("unexpected reservation {report:?}"),
                }
            }
            (granted, rejected, exhausted)
        };
        let workers = [(); 4].map(|_| scope.spawn(work));
        workers.map(|w| w.join().unwrap())
    });
    // No shared receipt log or fairness assumption. Every accepted unit
    // has a unique remaining capacity, with no omissions or duplicates.
    let [left, audits] = db.into_values();
    let mut granted = Vec::new();
    let mut rejected = 0;
    for (values, count, exhausted) in receipts {
        if exhausted {
            assert_eq!(left, 0);
        }
        granted.extend(values);
        rejected += count;
    }
    assert!(!granted.is_empty());
    granted.sort_unstable();
    assert!(granted.iter().copied().eq(left..CAPACITY));
    assert_eq!(audits, granted.len() as u32 + rejected);
}

#[test]
fn quota_reservations_without_an_observer() {
    compete::<GlobalLock>();
    compete::<Tl2>();
    compete::<Norec>();
}
