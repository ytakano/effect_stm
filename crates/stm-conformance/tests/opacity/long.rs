//! Two workers, each limited to one attempt. Pause inside the loop, after
//! buffering a write, and during publication. Validate every observed prefix.
use super::{Event, Gate, Observed, Recorder, history, thread};
use stm::{Backend, Error, Policy, Report};
use stm_backends::model::*;
use stm_workloads::explicit::long::*;

const INITIAL: [u32; 5] = [1, 2, 3, 4, 5];

#[derive(Clone, Copy, Debug)]
enum Op {
    Read,
    BadIndex,
    Add,
    Overflow,
    Nested,
}
use Op::*;

impl Op {
    fn run<B: Backend>(self, db: &Stm<B, 5>, cx: &mut Context<B, 5, 5>) -> Report<u32> {
        let policy = Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(u32::MAX);
        let a = db.values().slice(0).unwrap();
        match self {
            Read => sum::bind(db, a, 8, 4).unwrap().run(cx, policy),
            BadIndex => sum::bind(db, a, 5, 5).unwrap().run(cx, policy),
            Add => add::bind(db, a, 0, 8).unwrap().run(cx, policy),
            Overflow => add::bind(db, a, u32::MAX - 31, 8).unwrap().run(cx, policy),
            Nested => nested::bind(db, a, db.values().at(4).unwrap(), 2, 3, 1)
                .unwrap()
                .run(cx, policy),
        }
    }

    fn check(self, report: &Report<u32>) {
        let conflict = matches!(report.result, Err(Error::RetryLimit { .. }));
        assert_eq!(
            (report.attempts, report.conflicts),
            (1, u32::from(conflict))
        );
        if !conflict {
            match self {
                BadIndex => assert_eq!(report.result, Err(Error::OutOfBounds)),
                Overflow => assert_eq!(report.result, Err(Error::Arithmetic)),
                _ => assert!(report.result.is_ok(), "{self:?}: {report:?}"),
            }
        }
    }

    fn committed(self, old: [u32; 5], new: [u32; 5], report: &Report<u32>) -> bool {
        let [a, b, c, d, e] = old;
        let total = 2 * (a + b + c + d);
        let (want, cells) = match self {
            Read => (total, old),
            Add => (total + 12, [a + 2, b + 2, c + 2, d + 2, e]),
            Nested => (2 * a + 4, [a + 3, b + 3, c, d, 3 * a + 3]),
            BadIndex | Overflow => return false,
        };
        report.result == Ok(want) && new == cells
    }
}

#[derive(Clone, Copy, Debug)]
enum Stop {
    FirstRead,
    FirstWrite,
    LastWrite,
    Publish,
}

fn race<B: Backend>(ops: [Op; 2], stop: Stop) {
    let db = Stm::<Observed<B>>::with_layout(Layout::fixed(INITIAL)).unwrap();
    let mut left = Context::new();
    let mut right = Context::new();
    let mut trace = Vec::new();
    let reports = thread::scope(|s| {
        let (a, tx) = Gate::new();
        let (b, rx) = Gate::new();
        let first = s.spawn(|| tx.run(|| ops[0].run(&db, &mut left)));
        let second = s.spawn(|| rx.run(|| ops[1].run(&db, &mut right)));
        let mut writes = 0;
        let mut committing = false;
        loop {
            let e = a.next();
            trace.push((0, e));
            writes += usize::from(e == Event::Wrote(Ok(())));
            committing |= e == Event::Commit;
            if match stop {
                Stop::FirstRead => matches!(e, Event::ReadOut(Ok(_))),
                Stop::FirstWrite => writes == 1,
                Stop::LastWrite => writes == 8,
                Stop::Publish => committing && e == Event::Atomic(Step::Store(3)),
            } {
                break;
            }
            assert!(!e.terminal(), "{} missed {stop:?}: {trace:?}", B::ID);
        }
        trace.extend(b.batch(usize::MAX).into_iter().map(|e| (1, e)));
        trace.extend(a.batch(usize::MAX).into_iter().map(|e| (0, e)));
        [first.join().unwrap(), second.join().unwrap()]
    });
    for i in 0..2 {
        ops[i].check(&reports[i]);
        let committed = trace
            .iter()
            .any(|&(id, e)| id == i && e == Event::Committed(Ok(())));
        assert_eq!(reports[i].result.is_ok(), committed);
    }
    // Reuse both contexts on the same store before taking back its image.
    // DCTL and DCOTL may advance the clock once on a writer change.
    let delayed_clock = B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-");
    let check = Policy::max_attempts(1 + u32::from(delayed_clock)).unwrap();
    let checks = [&mut left, &mut right].map(|cx| {
        sum::bind(&db, db.values().slice(0).unwrap(), 8, 4)
            .unwrap()
            .run(cx, check)
    });
    let cells = db.into_values();
    assert_eq!(
        history::failure_with(INITIAL, &trace, Some(cells), |i, old, new| ops[i]
            .committed(*old, *new, &reports[i])),
        None,
        "{} {ops:?} {stop:?}: {reports:?} {trace:?}",
        B::ID
    );
    for r in checks {
        assert!(Read.committed(cells, cells, &r), "{} {r:?}", B::ID);
    }
}

fn schedules<B: Backend>() {
    for other in [Read, BadIndex, Add, Nested] {
        for stop in [
            Stop::FirstRead,
            Stop::FirstWrite,
            Stop::LastWrite,
            Stop::Publish,
        ] {
            race::<B>([Add, other], stop);
        }
        race::<B>([Overflow, other], Stop::LastWrite);
    }
    for first in [Read, BadIndex, Nested] {
        race::<B>([first, Add], Stop::FirstRead);
    }
}

#[test]
fn coherent_revisits_and_private_writes_even_when_the_last_iteration_fails() {
    schedules::<Global<Recorder>>();
    schedules::<Tl2<Recorder>>();
    schedules::<Dctl<Recorder>>();
    schedules::<Dcotl<Recorder>>();
    schedules::<TwoPlsf<Recorder>>();
    schedules::<Norec<Recorder>>();
    schedules::<Multiverse<Recorder>>();
    #[cfg(feature = "version32")]
    {
        schedules::<stm_backends::v32::model::Tl2<Recorder>>();
        schedules::<stm_backends::v32::model::Dctl<Recorder>>();
        schedules::<stm_backends::v32::model::Dcotl<Recorder>>();
        schedules::<stm_backends::v32::model::TwoPlsf<Recorder>>();
        schedules::<stm_backends::v32::model::Norec<Recorder>>();
        schedules::<stm_backends::v32::model::Multiverse<Recorder>>();
    }
}
