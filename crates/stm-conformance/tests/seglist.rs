//! D4 and RB5. Each generated request and every ownership transition is checked
//! against two ordinary stacks and a reconstruction of the full store.
#![forbid(unsafe_code)]
// Private copies for physical-image and fault-injection checks.
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/seglist.rs");
}

#[path = "segmented/locks.rs"]
mod locks;
#[path = "seglist/model.rs"]
mod model;
#[path = "seglist/run.rs"]
mod run;
use model::*;
use run::{call, snapshot};
use std::{sync::mpsc, thread};
use stm::{Counters, Error, Policy, PoolOwner, SegmentedError};
use stm_backends::{
    Dcotl, DcotlWithCounters, Dctl, DctlWithCounters, GlobalLock, Multiverse,
    MultiverseWithCounters, Norec, NorecWithCounters, Tl2, Tl2WithCounters, TwoPlsf,
    TwoPlsfWithCounters,
};
use stm_host::{CancelCause, GrowthError, Manager};
use stm_spi::{Attempt, SegmentedBackend, SegmentedRebase, SegmentedStore};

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
            let mut scratch = B::scratch::<1, 0>();
            let held = db.begin(&mut scratch).unwrap();
            let r = ready.publish(&mut m);
            held.abort();
            let r = if let Some(last) = locks::reader_conflict::<B>() {
                assert_eq!((r.attempts, r.conflicts), (2, 2));
                let failure = r.result.unwrap_err();
                assert_eq!(failure.error, GrowthError::Stm(Error::RetryLimit { last }));
                model.next_table_generation += 2;
                check(db, model, seed, 1);
                failure.prepared.publish(&mut m)
            } else {
                r
            };
            assert_eq!((r.attempts, r.conflicts), (1, 0));
            r.result.unwrap();
            model.publish();
        }
        check(db, model, seed, 1);
    }
}

fn sequential<B: SegmentedBackend>(after: impl Fn(&mut Db<B>)) -> Vec<Option<Counters>> {
    let mut totals = Vec::new();
    for seed in 0u32..100 {
        let mut rng = seed + 1;
        let mut model = State::new::<B>();
        let mut db = Db::<B>::try_new([0; 14], 1, model.budget).unwrap();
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
            // Preserve the actual shortage across maintenance before using
            // it to reserve. The ordinary operation is resubmitted at i=2.
            after(&mut db);
            if i == 1 {
                expansion(&db, &mut model, r.result.unwrap_err(), seed)
            }
        }
        totals.push(cx.take_counters());
        let (fixed, cells) = db.into_values().unwrap();
        let state = model.image();
        assert_eq!(&fixed, &state[..14]);
        assert_eq!(cells.collect::<Vec<_>>(), state[14..]);
    }
    totals
}

#[test]
fn independent_model() {
    sequential::<GlobalLock>(|_| {});
    sequential::<Tl2>(|_| {});
    sequential::<Norec>(|_| {});
    sequential::<Dctl>(|_| {});
    sequential::<Dcotl>(|_| {});
    sequential::<TwoPlsf>(|_| {});
    sequential::<Multiverse>(|_| {});
    #[cfg(feature = "version32")]
    {
        sequential::<stm_backends::v32::Tl2>(|_| {});
        sequential::<stm_backends::v32::Norec>(|_| {});
        sequential::<stm_backends::v32::Dctl>(|_| {});
        sequential::<stm_backends::v32::Dcotl>(|_| {});
        sequential::<stm_backends::v32::TwoPlsf>(|_| {});
        sequential::<stm_backends::v32::Multiverse>(|_| {});
    }
}

#[test]
fn independent_model_with_repeated_maintenance() {
    fn maintained<B: SegmentedRebase>(diagnostics: bool) {
        let totals = sequential::<B>(|db| {
            let owner = db.owner_id();
            let before = snapshot(db);
            db.rebase().unwrap();
            assert!(db.resume_growth().unwrap().is_none());
            assert_eq!(db.owner_id(), owner);
            assert_eq!(snapshot(db), before);
        });
        if diagnostics {
            // Compare all three cumulative measurements to the same seed
            // without maintenance, using a single Context for each sequence.
            assert_eq!(totals, sequential::<B>(|_| {}));
            for c in totals {
                let c = c.unwrap();
                assert!(c.cas_attempts.unwrap() > 0);
                assert!(c.scanned_entries.unwrap() > 0);
                assert!(c.validations.is_some());
            }
        } else {
            assert!(totals.iter().all(Option::is_none));
        }
    }

    maintained::<Tl2>(false);
    maintained::<Tl2WithCounters>(true);
    maintained::<Norec>(false);
    maintained::<NorecWithCounters>(true);
    maintained::<Dctl>(false);
    maintained::<DctlWithCounters>(true);
    maintained::<Dcotl>(false);
    maintained::<DcotlWithCounters>(true);
    maintained::<TwoPlsf>(false);
    maintained::<TwoPlsfWithCounters>(true);
    maintained::<Multiverse>(false);
    maintained::<MultiverseWithCounters>(true);
    #[cfg(feature = "version32")]
    {
        maintained::<stm_backends::v32::Tl2>(false);
        maintained::<stm_backends::v32::Tl2WithCounters>(true);
        maintained::<stm_backends::v32::Norec>(false);
        maintained::<stm_backends::v32::NorecWithCounters>(true);
        maintained::<stm_backends::v32::Dctl>(false);
        maintained::<stm_backends::v32::DctlWithCounters>(true);
        maintained::<stm_backends::v32::Dcotl>(false);
        maintained::<stm_backends::v32::DcotlWithCounters>(true);
        maintained::<stm_backends::v32::TwoPlsf>(false);
        maintained::<stm_backends::v32::TwoPlsfWithCounters>(true);
        maintained::<stm_backends::v32::Multiverse>(false);
        maintained::<stm_backends::v32::MultiverseWithCounters>(true);
    }
}

// Keep the only sender in the scope closure. If spawning the next worker
// unwinds, dropping the sender lets the waiting worker exit before join.
fn waiting_worker<'s>(
    scope: &'s thread::Scope<'s, '_>,
    task: impl FnOnce() -> u32 + Send + 's,
) -> (mpsc::Sender<()>, thread::ScopedJoinHandle<'s, Option<u32>>) {
    let (start, ready) = mpsc::channel();
    let worker = scope.spawn(move || {
        ready.recv().ok()?;
        Some(task())
    });
    (start, worker)
}

#[test]
fn first_worker_exits_if_the_second_cannot_start() {
    thread::scope(|scope| {
        let (start, first) = waiting_worker(scope, || panic!("worker started without permission"));
        drop(start);
        assert_eq!(first.join().unwrap(), None);
    });
}

fn completed_within_limit(attempts: u32, conflicts: u32) -> bool {
    matches!((attempts, conflicts), (1, 0) | (2, 1))
}

#[test]
fn completed_request_must_fit_the_two_attempt_policy() {
    assert!(completed_within_limit(1, 0));
    assert!(completed_within_limit(2, 1));
    assert!(!completed_within_limit(3, 2));
    assert!(!completed_within_limit(2, 2));
}

fn native<B: SegmentedBackend>() {
    let db = Db::<B>::try_new([0; 14], 2, u64::MAX).unwrap();
    let mut cx = Context::new();
    for v in [40, 60] {
        assert_eq!(
            call(&db, &mut cx, Op::Push(record(v)), policy()).result,
            Ok(Value::Word(v))
        );
    }
    let mut expected = snapshot(&db);
    assert_eq!((expected[0], expected[21]), (6, 5));
    let last = thread::scope(|s| {
        let [(read, reader), (write, writer)] = [false, true].map(|writer| {
            let db = &db;
            let mut cx = Context::new();
            waiting_worker(s, move || {
                let mut last = 60;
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
                        assert!(completed_within_limit(r.attempts, r.conflicts), "{r:?}");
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
                        if writer && !cancel {
                            last = x;
                        }
                    }
                }
                last
            })
        });
        read.send(()).unwrap();
        write.send(()).unwrap();
        reader.join().unwrap().unwrap();
        writer.join().unwrap().unwrap()
    });
    assert_eq!(
        call(&db, &mut cx, Op::Sum(false), policy()).result,
        Ok(Value::Word(100))
    );
    expected[19..21].fill(last);
    expected[15..17].fill(100 - last);
    let actual = snapshot(&db);
    assert_eq!(actual, expected);
    assert!(covers(&actual));
}

#[test]
fn native_workers_without_history_logging() {
    native::<GlobalLock>();
    native::<Tl2>();
    native::<Norec>();
    native::<Dctl>();
    native::<Dcotl>();
    native::<TwoPlsf>();
    native::<Multiverse>();
    #[cfg(feature = "version32")]
    {
        native::<stm_backends::v32::Tl2>();
        native::<stm_backends::v32::Norec>();
        native::<stm_backends::v32::Dctl>();
        native::<stm_backends::v32::Dcotl>();
        native::<stm_backends::v32::TwoPlsf>();
        native::<stm_backends::v32::Multiverse>();
    }
}

#[test]
fn pair_log_limits_and_reuse() {
    fn limits<B: SegmentedBackend>() {
        let db = Db::<B>::try_new([0; 14], 2, u64::MAX).unwrap();
        let mut cx = Context::new();
        for v in [40, 60] {
            let r = call(&db, &mut cx, Op::Push(record(v)), policy());
            assert_eq!(
                (r.result, r.attempts, r.conflicts),
                (Ok(Value::Word(v)), 1, 0)
            );
        }
        let before = snapshot(&db);
        let pair = |cancel| {
            seglist::fixture::replace_pair(
                &db,
                seglist::fixture::pool(&db),
                record(30),
                record(70),
                cancel,
            )
            .unwrap()
        };
        let mut small = seglist::Context::<B, 6, 2>::new();
        for (cancel, error) in [(false, Error::WriteFull), (true, Error::Aborted(7))] {
            let r = pair(cancel).run(&mut small, policy());
            assert_eq!(
                (r.result, r.attempts, r.conflicts),
                (Err(SegmentedError::Stm(error)), 1, 0)
            );
            assert_eq!(snapshot(&db), before);
        }
        let mut tight = seglist::Context::<B, 6, 4>::new();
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
        assert_eq!(&after[15..17], &[70, 70]);
        assert_eq!(&after[19..21], &[30, 30]);
        assert!(covers(&after));
    }
    limits::<GlobalLock>();
    limits::<Tl2>();
    limits::<Norec>();
    limits::<Dctl>();
    limits::<Dcotl>();
    limits::<TwoPlsf>();
    limits::<Multiverse>();
    #[cfg(feature = "version32")]
    {
        limits::<stm_backends::v32::Tl2>();
        limits::<stm_backends::v32::Norec>();
        limits::<stm_backends::v32::Dctl>();
        limits::<stm_backends::v32::Dcotl>();
        limits::<stm_backends::v32::TwoPlsf>();
        limits::<stm_backends::v32::Multiverse>();
    }
}

#[test]
fn parked_publication_and_cross_segment_links_survive_rebase() {
    use stm_host::Resumed;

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
        let mut db = Db::<B>::try_new([0; 14], 1, state.budget).unwrap();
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
        check(&db, &state, 0, 2);
        check_request(&db, &mut state, &mut cx, push).unwrap();
        let original = snapshot(&db);
        let (old_head, old_link) = (original[0], original[21]);
        assert_eq!((old_head, old_link), (6, 5));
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
            let saved = snapshot(&db);
            assert_eq!((saved[0], saved[21]), (old_head, old_link));
            assert_eq!(
                check_request(&db, &mut state, &mut cx, Op::Sum(false)),
                Ok(Value::Word(100))
            );
        }
        for _ in 0..2 {
            check_request(&db, &mut state, &mut cx, Op::Pop).unwrap();
        }
        db.rebase().unwrap();
        check_request(&db, &mut state, &mut cx, Op::Push(record(40))).unwrap();
        check_request(&db, &mut state, &mut cx, push).unwrap();
        assert_eq!((state.image()[0], state.image()[21]), (10, 9));

        // Both node numbers have been reused. Reintroduce an old root
        // and an old internal link separately using the trusted SPI.
        let mut seed = B::scratch::<1, 1>();
        for (slot, reference, op) in [(0, old_head, Op::Pop), (21, old_link, Op::Sum(false))] {
            let mut tx = db.begin(&mut seed).unwrap();
            tx.write(slot, reference).unwrap();
            tx.commit().unwrap();
            let stale = snapshot(&db);
            for _ in 0..2 {
                db.rebase().unwrap();
                let r = call(&db, &mut cx, op, policy());
                assert_eq!(
                    (r.result, r.attempts, r.conflicts),
                    (Err(SegmentedError::Stm(Error::InvalidRef)), 1, 0)
                );
                assert_eq!(snapshot(&db), stale);
            }
            let mut tx = db.begin(&mut seed).unwrap();
            tx.write(slot, state.image()[slot]).unwrap();
            tx.commit().unwrap();
            check(&db, &state, 0, 0);
            check_request(&db, &mut state, &mut cx, Op::Sum(false)).unwrap();
        }
        check_request(&db, &mut state, &mut cx, Op::Pop).unwrap();
        let mut tx = db.begin(&mut seed).unwrap();
        tx.write(18, (u32::MAX >> 2) << 1).unwrap();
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
    run::<Dctl>();
    run::<DctlWithCounters>();
    run::<Dcotl>();
    run::<DcotlWithCounters>();
    run::<TwoPlsf>();
    run::<TwoPlsfWithCounters>();
    run::<Multiverse>();
    run::<MultiverseWithCounters>();
    #[cfg(feature = "version32")]
    {
        run::<stm_backends::v32::Tl2>();
        run::<stm_backends::v32::Tl2WithCounters>();
        run::<stm_backends::v32::Norec>();
        run::<stm_backends::v32::NorecWithCounters>();
        run::<stm_backends::v32::Dctl>();
        run::<stm_backends::v32::DctlWithCounters>();
        run::<stm_backends::v32::Dcotl>();
        run::<stm_backends::v32::DcotlWithCounters>();
        run::<stm_backends::v32::TwoPlsf>();
        run::<stm_backends::v32::TwoPlsfWithCounters>();
        run::<stm_backends::v32::Multiverse>();
        run::<stm_backends::v32::MultiverseWithCounters>();
    }
}
