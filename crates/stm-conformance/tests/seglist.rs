//! D4. Each generated request and every ownership transition is checked
//! against two ordinary stacks and a reconstruction of the full store.
#![forbid(unsafe_code)]
#[path = "seglist/model.rs"]
mod model;
#[path = "seglist/run.rs"]
mod run;
use model::*;
use run::{call, snapshot};
use stm::{ConflictReason, Error, Policy, PoolOwner, SegmentedError};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_host::{CancelCause, GrowthError, Manager};
use stm_spi::{Attempt, SegmentedBackend, SegmentedStore};

fn policy() -> Policy {
    Policy::max_attempts(2).unwrap()
}

fn check<B: SegmentedBackend>(db: &Db<B>, model: &State, seed: u32, i: u32) {
    let observed = snapshot(db);
    assert_eq!(observed, model.image(), "{} seed={seed} request={i}", B::ID);
    assert!(covers(&observed));
}

fn expansion<B: SegmentedBackend>(db: &Db<B>, model: &mut State, err: SegmentedError, seed: u32) {
    let mut m = Manager::new(policy()).unwrap();
    for cancel in [true, false] {
        let r = db.reserve(err, &mut m);
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        let right = r.result.unwrap().unwrap();
        model.reserve();
        check(db, model, seed, 1);
        let busy = db.reserve(err, &mut m);
        assert_eq!(
            (busy.result.unwrap_err(), busy.attempts, busy.conflicts),
            (GrowthError::InProgress, 1, 0)
        );
        check(db, model, seed, 1);
        let ready = right.prepare(&mut m).unwrap();
        check(db, model, seed, 1);
        if cancel {
            let r = ready.cancel(&mut m);
            assert_eq!(
                (r.cause, r.attempts, r.conflicts),
                (CancelCause::Requested, 1, 0)
            );
            r.result.unwrap();
            model.reserved = false;
        } else {
            let mut scratch = B::scratch::<0, 0>();
            let held = db.begin(&mut scratch).unwrap();
            let failed = ready.publish(&mut m);
            held.abort();
            assert_eq!((failed.attempts, failed.conflicts), (2, 2));
            let failure = failed.result.unwrap_err();
            assert_eq!(
                failure.error,
                GrowthError::Stm(Error::RetryLimit {
                    last: ConflictReason::Begin
                })
            );
            check(db, model, seed, 1);
            let r = failure.prepared.publish(&mut m);
            assert_eq!((r.attempts, r.conflicts), (1, 0));
            r.result.unwrap();
            model.publish();
        }
        check(db, model, seed, 1);
    }
}

fn sequential<B: SegmentedBackend>() {
    for seed in 0u32..100 {
        let mut rng = seed + 1;
        let mut model = State::new::<B>();
        let db = Db::<B>::try_new([0; 13], 1, model.budget).unwrap();
        let mut cx = Context::new();
        check(&db, &model, seed, 0);
        for i in 0..1000 {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let a = record(rng);
            let b = record(rng.rotate_left(7));
            let op = match i {
                0 => Op::Push(record(40)),
                1 | 2 => Op::Push(record(60)),
                3 => Op::Replace(record(30), record(70), true),
                4 => Op::Replace(record(30), record(70), false),
                5 => Op::Sum(true),
                6 => Op::Sum(false),
                _ => match rng % 10 {
                    0 | 1 => Op::Push(a),
                    2 | 3 => Op::Pop,
                    4 => Op::Replace(a, b, true),
                    5 => Op::Replace(
                        Record {
                            left: rng,
                            right: !rng,
                        },
                        b,
                        false,
                    ),
                    6 | 7 => Op::Replace(a, b, false),
                    _ => Op::Sum(rng & 1 == 1),
                },
            };
            let expected = model.apply(op, db.owner_id());
            let r = call(&db, &mut cx, op, policy());
            assert_eq!(
                (r.result, r.attempts, r.conflicts),
                (expected, 1, 0),
                "{} seed={seed} request={i} {op:?}",
                B::ID
            );
            check(&db, &model, seed, i);
            if i == 1 {
                expansion(&db, &mut model, expected.unwrap_err(), seed)
            }
        }
        let (fixed, cells) = db.into_values().unwrap();
        let state = model.image();
        assert_eq!(&fixed, &state[..13]);
        assert_eq!(cells.collect::<Vec<_>>(), state[13..]);
    }
}

#[test]
fn independent_model() {
    sequential::<GlobalLock>();
    sequential::<Tl2>();
    sequential::<Norec>();
}

fn native<B: SegmentedBackend>() {
    let db = Db::<B>::try_new([0; 13], 2, u64::MAX).unwrap();
    let mut cx = Context::new();
    for v in [40, 60] {
        assert_eq!(
            call(&db, &mut cx, Op::Push(record(v)), policy()).result,
            Ok(Value::Word(v))
        );
    }
    std::thread::scope(|s| {
        for writer in [false, true] {
            let db = &db;
            s.spawn(move || {
                let mut cx = Context::new();
                for i in 0..5000 {
                    let cancel = i % 3 == 0;
                    let x = if i % 2 == 0 { 30 } else { 60 };
                    let op = if writer {
                        Op::Replace(record(x), record(100 - x), cancel)
                    } else {
                        Op::Sum(cancel)
                    };
                    let r = call(db, &mut cx, op, policy());
                    if matches!(r.result, Err(SegmentedError::Stm(Error::RetryLimit { .. }))) {
                        assert_eq!((r.attempts, r.conflicts), (2, 2));
                    } else {
                        assert_eq!(r.attempts, r.conflicts + 1);
                        let expected = if cancel {
                            Err(SegmentedError::Stm(Error::Aborted(if writer {
                                7
                            } else {
                                8
                            })))
                        } else {
                            Ok(Value::Word(if writer { x } else { 100 }))
                        };
                        assert_eq!(r.result, expected);
                    }
                }
            });
        }
    });
    assert_eq!(
        call(&db, &mut cx, Op::Sum(false), policy()).result,
        Ok(Value::Word(100))
    );
    assert!(covers(&snapshot(&db)));
}

#[test]
fn native_workers_without_history_logging() {
    native::<GlobalLock>();
    native::<Tl2>();
    native::<Norec>();
}

#[test]
fn pair_log_limits_and_reuse() {
    fn limits<B: SegmentedBackend>() {
        let db = Db::<B>::try_new([0; 13], 2, u64::MAX).unwrap();
        for v in [40, 60] {
            call(&db, &mut Context::new(), Op::Push(record(v)), policy())
                .result
                .unwrap();
        }
        let before = snapshot(&db);
        let pair = |cancel| {
            seglist::replace_pair::bind(&db, db.pool(), record(30), record(70), cancel).unwrap()
        };
        let mut small = seglist::Context::<B, 5, 2>::new();
        for (cancel, error) in [(false, Error::WriteFull), (true, Error::Aborted(7))] {
            let r = pair(cancel).run(&mut small, policy());
            assert_eq!(
                (r.result, r.attempts, r.conflicts),
                (Err(SegmentedError::Stm(error)), 1, 0)
            );
            assert_eq!(snapshot(&db), before);
        }
        let mut tight = seglist::Context::<B, 5, 4>::new();
        for budget in [0, seglist::replace_pair::K - 1] {
            let r = pair(false).run(&mut tight, policy().with_instruction_budget(budget));
            assert_eq!(
                (r.result, r.attempts, r.conflicts),
                (Err(SegmentedError::Stm(Error::Budget)), 1, 0)
            );
            assert_eq!(snapshot(&db), before);
        }
        let r = pair(false).run(
            &mut tight,
            policy().with_instruction_budget(seglist::replace_pair::K),
        );
        assert_eq!((r.result, r.attempts, r.conflicts), (Ok(30), 1, 0));
        let after = snapshot(&db);
        assert_eq!(&after[14..16], &[70, 70]);
        assert_eq!(&after[18..20], &[30, 30]);
        assert!(covers(&after));
    }
    limits::<GlobalLock>();
    limits::<Tl2>();
    limits::<Norec>();
}

#[test]
fn parked_publication_and_cross_segment_links_survive_rebase() {
    use stm_backends::{NorecWithCounters, Tl2WithCounters};
    use stm_host::Resumed;
    use stm_spi::SegmentedRebase;

    fn check_request<B: SegmentedRebase>(
        db: &Db<B>,
        model: &mut State,
        cx: &mut Context<B>,
        op: Op,
    ) -> Result<Value, SegmentedError> {
        let expected = model.apply(op, db.owner_id());
        let report = call(db, cx, op, policy());
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (expected, 1, 0)
        );
        check(db, model, 0, 0);
        expected
    }

    fn run<B: SegmentedRebase>() {
        let mut state = State::new::<B>();
        let mut db = Db::<B>::try_new([0; 13], 1, state.budget).unwrap();
        let mut cx = Context::new();
        let mut m = Manager::new(policy()).unwrap();
        check_request(&db, &mut state, &mut cx, Op::Push(record(40))).unwrap();
        let push = Op::Push(record(60));
        let shortage = check_request(&db, &mut state, &mut cx, push).unwrap_err();
        let r = db.reserve(shortage, &mut m);
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        state.reserve();
        r.result
            .unwrap()
            .unwrap()
            .prepare(&mut m)
            .unwrap()
            .park()
            .unwrap();
        db.rebase().unwrap();
        check(&db, &state, 0, 1);
        let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
            panic!()
        };
        let r = p.publish(&mut m);
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        r.result.unwrap();
        state.publish();
        check_request(&db, &mut state, &mut cx, push).unwrap();
        let old_head = snapshot(&db)[0];
        for n in 0..3 {
            let pair = |abort| Op::Replace(record(30 + n), record(70 - n), abort);
            db.rebase().unwrap();
            check(&db, &state, 0, n);
            assert_eq!(
                check_request(&db, &mut state, &mut cx, pair(true)),
                Err(SegmentedError::Stm(Error::Aborted(7)))
            );
            check_request(&db, &mut state, &mut cx, pair(false)).unwrap();
            db.rebase().unwrap();
            check(&db, &state, 0, n);
            assert_eq!(
                check_request(&db, &mut state, &mut cx, Op::Sum(false)),
                Ok(Value::Word(100))
            );
        }
        check_request(&db, &mut state, &mut cx, Op::Pop).unwrap();
        db.rebase().unwrap();
        check_request(&db, &mut state, &mut cx, push).unwrap();
        assert_ne!(old_head, snapshot(&db)[0]);

        // Only this fixture may reintroduce an old, well-formed reference.
        // The second node now has a higher generation. Rebase cannot make
        // the old reference valid again or clear generation exhaustion.
        let mut seed = B::scratch::<0, 1>();
        let mut tx = db.begin(&mut seed).unwrap();
        tx.write(0, old_head).unwrap();
        tx.commit().unwrap();
        let stale = snapshot(&db);
        for _ in 0..2 {
            db.rebase().unwrap();
            let r = call(&db, &mut cx, Op::Pop, policy());
            assert_eq!(
                (r.result, r.attempts, r.conflicts),
                (Err(SegmentedError::Stm(Error::InvalidRef)), 1, 0)
            );
            assert_eq!(snapshot(&db), stale);
        }
        let mut tx = db.begin(&mut seed).unwrap();
        tx.write(0, state.image()[0]).unwrap();
        tx.commit().unwrap();
        check_request(&db, &mut state, &mut cx, Op::Pop).unwrap();
        let mut tx = db.begin(&mut seed).unwrap();
        tx.write(17, (u32::MAX >> 2) << 1).unwrap();
        tx.commit().unwrap();
        let retired = snapshot(&db);
        db.rebase().unwrap();
        let r = call(&db, &mut cx, push, policy());
        assert_eq!(
            (r.result, r.attempts, r.conflicts),
            (Err(SegmentedError::Stm(Error::GenerationExhausted)), 1, 0)
        );
        assert_eq!(snapshot(&db), retired);
    }
    run::<Tl2>();
    run::<Tl2WithCounters>();
    run::<Norec>();
    run::<NorecWithCounters>();
}
