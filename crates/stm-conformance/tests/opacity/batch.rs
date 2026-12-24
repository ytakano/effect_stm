//! Each worker makes one attempt. Check every prefix and require a single
//! serial order for the observed reads, public results and final store.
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
fn batch_commits_rejections_and_aborted_observations() {
    schedules::<SsStm<Recorder>>();
    schedules::<SsStmBase<Recorder>>();
    schedules::<Global<Recorder>>();
    schedules::<Tl2<Recorder>>();
    schedules::<Dctl<Recorder>>();
    schedules::<Dcotl<Recorder>>();
    schedules::<TwoPlsf<Recorder>>();
    schedules::<Norec<Recorder>>();
    schedules::<Multiverse<Recorder>>();
    #[cfg(feature = "version32")]
    {
        schedules::<stm_backends::v32::model::SsStm<Recorder>>();
        schedules::<stm_backends::v32::model::SsStmBase<Recorder>>();
        schedules::<stm_backends::v32::model::Tl2<Recorder>>();
        schedules::<stm_backends::v32::model::Dctl<Recorder>>();
        schedules::<stm_backends::v32::model::Dcotl<Recorder>>();
        schedules::<stm_backends::v32::model::TwoPlsf<Recorder>>();
        schedules::<stm_backends::v32::model::Norec<Recorder>>();
        schedules::<stm_backends::v32::model::Multiverse<Recorder>>();
    }
}

#[test]
fn ss_stm_uses_the_bound_read_prefix_on_every_attempt() {
    check_prefix::<SsStm<Recorder>>();
    check_prefix::<SsStmBase<Recorder>>();
    #[cfg(feature = "version32")]
    {
        check_prefix::<stm_backends::v32::model::SsStm<Recorder>>();
        check_prefix::<stm_backends::v32::model::SsStmBase<Recorder>>();
    }
}

fn check_prefix<B: Backend>() {
    let db = Stm::<Observed<B>>::with_layout(Layout::fixed(INITIAL)).unwrap();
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
            assert_eq!(gate.batch(16), [Event::version_load::<B>(version); 16]);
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
                        .filter(|e| **e == Event::version_cas::<B>(version))
                        .count(),
                    16
                );
                assert_eq!(
                    rest.iter()
                        .filter(|e| **e == Event::version_load::<B>(version))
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
