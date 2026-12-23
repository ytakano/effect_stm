//! Check every prefix of a pair of attempts and require a single serial
//! order for the observed reads, public results and final store.
#[path = "../support/batch.rs"]
mod inputs;

use super::{Event, Gate, Observed, Recorder, history, thread};
use inputs::{OPS, Op::*, Request};
use stm::{Backend, Error, Policy};
use stm_backends::model::*;
use stm_workloads::explicit::batch::{Context, Layout, Stm, mix32768};

const INITIAL: [u32; 16] = [40; 16];
const WRITER: Request = Request {
    op: Write16,
    start: 0,
    salt: 11,
    limit: 65520,
};

#[derive(Clone, Copy, Debug)]
enum Stop {
    FirstRead,
    FirstWrite,
    Publication,
    Rejection,
}

fn race<B: Backend>(requests: [Request; 2], stop: Stop) {
    let db = Stm::<Observed<B>>::with_layout(Layout::fixed(INITIAL)).unwrap();
    let mut left = Context::new();
    let mut right = Context::new();
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(mix32768::K);
    let mut trace = Vec::new();
    let reports = thread::scope(|s| {
        let (a, tx) = Gate::new();
        let (b, rx) = Gate::new();
        let first = s.spawn(|| tx.run(|| requests[0].run(&db, &mut left, policy)));
        let second = s.spawn(|| rx.run(|| requests[1].run(&db, &mut right, policy)));
        let mut committing = false;
        loop {
            let e = a.next();
            trace.push((0, e));
            committing |= e == Event::Commit;
            if match stop {
                Stop::FirstRead => matches!(e, Event::ReadOut(Ok(_))),
                Stop::FirstWrite => e == Event::Wrote(Ok(())),
                // The writer adds two to each 40. Stop at its first data store.
                Stop::Publication => committing && e == Event::Atomic(Step::Store(42)),
                Stop::Rejection => e == Event::Abort,
            } {
                break;
            }
            assert!(!e.terminal(), "{} missed {stop:?}: {trace:?}", B::ID);
        }
        trace.extend(b.batch(usize::MAX).into_iter().map(|e| (1, e)));
        trace.extend(a.batch(usize::MAX).into_iter().map(|e| (0, e)));
        [first.join().unwrap(), second.join().unwrap()]
    });
    for (i, report) in reports.iter().enumerate() {
        let conflict = matches!(report.result, Err(Error::RetryLimit { .. }));
        assert_eq!(
            (report.attempts, report.conflicts),
            (1, u32::from(conflict))
        );
        assert_eq!(
            report.result.is_ok(),
            trace.contains(&(i, Event::Committed(Ok(()))))
        );
    }
    if matches!(stop, Stop::Rejection) {
        assert_eq!(reports[0].result, Err(Error::Aborted(1)));
        assert_eq!(
            trace
                .iter()
                .filter(|(i, e)| *i == 0 && matches!(e, Event::ReadOut(Ok(_))))
                .count(),
            16
        );
    }
    // A writer change can require a second attempt on DCTL and DCOTL.
    let probe = Request {
        op: Read16,
        ..WRITER
    };
    let checks =
        [&mut left, &mut right].map(|cx| probe.run(&db, cx, Policy::max_attempts(2).unwrap()));
    let cells = db.into_values();
    for check in checks {
        assert_eq!(
            check.result,
            Ok(WRITER.salt + cells.iter().sum::<u32>()),
            "{}",
            B::ID
        );
    }
    assert_eq!(
        history::failure(INITIAL, &trace, Some(cells)),
        None,
        "{} {requests:?} {stop:?} {reports:?} {trace:?}",
        B::ID
    );
    assert!(
        (0..2).any(|first| {
            let mut model = INITIAL;
            for i in [first, 1 - first] {
                if !matches!(reports[i].result, Err(Error::RetryLimit { .. }))
                    && requests[i].apply(&mut model) != reports[i].result
                {
                    return false;
                }
            }
            model == cells && history::ordered(INITIAL, &trace, cells, first)
        }),
        "{} {requests:?} {stop:?} {reports:?} {trace:?}",
        B::ID
    );
}

fn schedules<B: Backend>() {
    for op in OPS {
        let other = Request {
            op,
            start: 1,
            salt: 7,
            ..WRITER
        };
        race::<B>([other, WRITER], Stop::FirstRead);
        race::<B>([WRITER, other], Stop::FirstWrite);
        race::<B>([WRITER, other], Stop::Publication);
    }
    let rejected = Request { limit: 0, ..WRITER };
    race::<B>([rejected, WRITER], Stop::Rejection);
    race::<B>([rejected, WRITER], Stop::FirstRead);
    // Different destinations, with each worker reading the other's update.
    let one = Request { op: Base, ..WRITER };
    race::<B>([one, Request { start: 1, ..one }], Stop::FirstWrite);
    race::<B>([one, one], Stop::FirstWrite);
}

#[test]
#[cfg(feature = "ss-stm")]
fn ss_stm_uses_the_bound_read_prefix_on_every_attempt() {
    let db = Stm::<Observed<SsStm<Recorder>>>::with_layout(Layout::fixed(INITIAL)).unwrap();
    let mut cx = Context::new();
    let policy = Policy::max_attempts(2).unwrap();
    thread::scope(|s| {
        let (gate, port) = Gate::new();
        let worker = s.spawn(|| port.run(|| WRITER.run(&db, &mut cx, policy)));
        assert_eq!(gate.next(), Event::Begin);
        for attempt in 1..=2 {
            assert_eq!(gate.next(), Event::Began(Ok(())));
            assert_eq!(gate.next(), Event::Prefetch);
            let version = if attempt == 1 { 0 } else { 2 };
            assert_eq!(gate.batch(16), [Event::Atomic(Step::Load(version)); 16]);
            assert_eq!(gate.next(), Event::Prefetched);
            if attempt == 1 {
                // Force a retry after the snapshot, before the first value.
                assert_eq!(WRITER.run(&db, &mut Context::new(), policy).result, Ok(651));
                assert_eq!(gate.next(), Event::Read(0));
                let mut rejected = false;
                loop {
                    let event = gate.next();
                    if let Event::ReadOut(result) = event {
                        assert_eq!(result, Err(stm::Fault::Conflict(stm::ConflictReason::Read)));
                        rejected = true;
                    }
                    if event.terminal() {
                        assert_eq!(event, Event::Aborted);
                        break;
                    }
                }
                assert!(rejected);
                gate.expect_retry();
            } else {
                let rest = gate.batch(usize::MAX);
                assert_eq!(rest.last(), Some(&Event::Committed(Ok(()))));
                assert_eq!(
                    rest.iter()
                        .filter(|e| matches!(e, Event::Atomic(Step::Cas(_))))
                        .count(),
                    16
                );
                assert_eq!(
                    rest.iter()
                        .filter(|e| matches!(e, Event::Atomic(Step::Load(_))))
                        .count(),
                    16
                );
            }
        }
        let report = worker.join().unwrap();
        assert_eq!(
            (report.attempts, report.conflicts, report.result),
            (2, 1, Ok(683))
        );
    });
    assert_eq!(db.into_values(), [44; 16]);
}

#[cfg(feature = "ss-stm")]
fn pause_before_early_cas(
    gate: &Gate,
    db: &Stm<Observed<SsStmEarly<Recorder>>, 16>,
) -> Vec<(usize, Event)> {
    // The first attempt remains optimistic. Invalidate it after prefetch.
    assert_eq!(gate.next(), Event::Begin);
    assert_eq!(gate.next(), Event::Began(Ok(())));
    assert_eq!(gate.next(), Event::Prefetch);
    assert_eq!(gate.batch(16), [Event::Atomic(Step::Load(0)); 16]);
    assert_eq!(gate.next(), Event::Prefetched);
    let one = Policy::max_attempts(1).unwrap();
    assert_eq!(WRITER.run(db, &mut Context::new(), one).result, Ok(651));
    loop {
        let e = gate.next();
        if e.terminal() {
            assert_eq!(e, Event::Aborted);
            break;
        }
    }
    gate.expect_retry();
    // The new history starts at the completed writer's image.
    let mut trace = vec![(0, Event::Begin)];
    for expected in [
        Event::Began(Ok(())),
        Event::PrepareRetry(0),
        Event::Atomic(Step::Load(2)),
    ] {
        assert_eq!(gate.next(), expected);
        trace.push((0, expected));
    }
    trace
}

#[test]
#[cfg(feature = "ss-stm")]
fn early_retry_excludes_a_reader_and_releases_on_commit_or_rejection() {
    for limit in [65520, 660] {
        let db =
            Stm::<Observed<SsStmEarly<Recorder>>>::with_layout(Layout::fixed(INITIAL)).unwrap();
        let mut cx = Context::new();
        let one = Policy::max_attempts(1).unwrap();
        let update = Request {
            op: Base,
            limit,
            ..WRITER
        };
        let reader = Request {
            op: Read16,
            ..WRITER
        };
        let (report, trace) = thread::scope(|s| {
            let (gate, port) = Gate::new();
            let worker =
                s.spawn(|| port.run(|| update.run(&db, &mut cx, Policy::max_attempts(2).unwrap())));
            let mut trace = pause_before_early_cas(&gate, &db);
            for expected in [
                Event::Atomic(Step::Cas(Ok(2))),
                Event::PreparedRetry(Ok(())),
            ] {
                assert_eq!(gate.next(), expected);
                trace.push((0, expected));
            }
            let (other, port) = Gate::new();
            let peer = s.spawn(|| port.run(|| reader.run(&db, &mut Context::new(), one)));
            trace.extend(other.batch(usize::MAX).into_iter().map(|e| (1, e)));
            assert_eq!(
                peer.join().unwrap().result,
                Err(Error::RetryLimit {
                    last: stm::ConflictReason::Read
                })
            );
            trace.extend(gate.batch(usize::MAX).into_iter().map(|e| (0, e)));
            (worker.join().unwrap(), trace)
        });
        assert_eq!((report.attempts, report.conflicts), (2, 1));
        let mut expected = [42; 16];
        assert_eq!(report.result, update.apply(&mut expected));
        assert_eq!(
            reader.run(&db, &mut cx, one).result,
            reader.apply(&mut expected)
        );
        assert_eq!(db.into_values(), expected);
        assert_eq!(history::failure([42; 16], &trace, Some(expected)), None);
    }
}

#[test]
#[cfg(feature = "ss-stm")]
fn lost_early_cas_reports_retry_limit_and_preserves_the_winner() {
    let db = Stm::<Observed<SsStmEarly<Recorder>>>::with_layout(Layout::fixed(INITIAL)).unwrap();
    let mut cx = Context::new();
    let one = Policy::max_attempts(1).unwrap();
    let update = Request { op: Base, ..WRITER };
    let (report, trace) = thread::scope(|s| {
        let (gate, port) = Gate::new();
        let worker =
            s.spawn(|| port.run(|| update.run(&db, &mut cx, Policy::max_attempts(2).unwrap())));
        let mut trace = pause_before_early_cas(&gate, &db);
        let (other, port) = Gate::new();
        let peer = s.spawn(|| port.run(|| WRITER.run(&db, &mut Context::new(), one)));
        trace.extend(other.batch(usize::MAX).into_iter().map(|e| (1, e)));
        assert_eq!(peer.join().unwrap().result, Ok(683));
        let rest = gate.batch(usize::MAX);
        assert_eq!(
            rest,
            [
                Event::Atomic(Step::Cas(Err(4))),
                Event::PreparedRetry(Err(stm::Fault::Conflict(stm::ConflictReason::WriteLock))),
                Event::Abort,
                Event::Aborted,
            ]
        );
        trace.extend(rest.into_iter().map(|e| (0, e)));
        (worker.join().unwrap(), trace)
    });
    assert_eq!((report.attempts, report.conflicts), (2, 2));
    assert_eq!(
        report.result,
        Err(Error::RetryLimit {
            last: stm::ConflictReason::WriteLock,
        })
    );
    let reader = Request {
        op: Read16,
        ..WRITER
    };
    let mut expected = [44; 16];
    assert_eq!(
        reader.run(&db, &mut cx, one).result,
        reader.apply(&mut expected)
    );
    let cells = db.into_values();
    assert_eq!(cells, expected);
    assert_eq!(history::failure([42; 16], &trace, Some(cells)), None);
}

#[test]
fn batch_commits_rejections_and_aborted_observations() {
    schedules::<Global<Recorder>>();
    schedules::<Tl2<Recorder>>();
    schedules::<Dctl<Recorder>>();
    schedules::<Dcotl<Recorder>>();
    schedules::<TwoPlsf<Recorder>>();
    schedules::<Norec<Recorder>>();
    schedules::<Multiverse<Recorder>>();
    #[cfg(feature = "ss-stm")]
    schedules::<SsStm<Recorder>>();
    #[cfg(feature = "ss-stm")]
    schedules::<SsStmLate<Recorder>>();
    #[cfg(feature = "version64")]
    {
        schedules::<Tl2Wide<Recorder>>();
        schedules::<DctlWide<Recorder>>();
        schedules::<DcotlWide<Recorder>>();
        schedules::<TwoPlsfWide<Recorder>>();
        schedules::<NorecWide<Recorder>>();
        schedules::<MultiverseWide<Recorder>>();
    }
}
