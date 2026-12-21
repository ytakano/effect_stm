//! Check both fields in public results and every SPI observation, including
//! reads in attempts that later fail or are still live at a prefix.
use super::*;
use crate::fixture::{Fixture, from_snapshot};
use stm_workloads::readings::{
    Context, Node, Reading, Stm, connect, follow, observe, replace, revise,
};

#[derive(Clone, Copy, Debug)]
enum Job {
    Replace,
    HalfWrite,
    Whole,
    Fields,
    AbortRead,
    Revise,
    DiscardRevise,
    Connect,
    Follow,
}
use Job::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct Pair(&'static str, [Job; 2]);

pub(super) const CASES: &[Pair] = &[
    Pair("readings-whole", [Replace, Whole]),
    Pair("readings-fields", [Replace, Fields]),
    Pair("readings-read-abort", [Replace, AbortRead]),
    Pair("readings-half-write", [HalfWrite, Whole]),
    Pair("readings-discard", [DiscardRevise, Fields]),
    Pair("readings-revise", [Revise, Whole]),
    Pair("readings-link", [Connect, Follow]),
];

// The scheduler stores u32 reports. Only these four exact pairs are legal,
// and the serial model further restricts which one each operation may return.
fn encode(x: Reading) -> u32 {
    match (x.id, x.value) {
        (1, 10) | (2, 20) | (3, 22) | (4, 40) => x.id,
        _ => u32::MAX,
    }
}

impl Job {
    fn execute<B: Backend>(self, db: &Stm<B, 7, stm::TypedArena<2, Node>>) -> Report<u32> {
        let mut cx = Context::<_, 4, 2>::new();
        let p = Policy::max_attempts(1).unwrap();
        let p = match self {
            // Stop just before the second write or just after both reads.
            HalfWrite => p.with_instruction_budget(replace::K - 2),
            AbortRead => p.with_instruction_budget(observe::K - 1),
            _ => p,
        };
        let a = db.typed_arena().unwrap();
        let x = Reading { id: 2, value: 20 };
        let report = match self {
            Replace | HalfWrite => replace::bind(db, a, x).unwrap().run(&mut cx, p),
            Whole | Fields | AbortRead => observe::bind(db, a, 0, !matches!(self, Whole))
                .unwrap()
                .run(&mut cx, p),
            Revise | DiscardRevise => revise::bind(db, a, 0, x, matches!(self, DiscardRevise))
                .unwrap()
                .run(&mut cx, p),
            Connect => connect::bind(db, a, 0, 0).unwrap().run(&mut cx, p),
            Follow => follow::bind(db, a, true).unwrap().run(&mut cx, p),
        };
        Report {
            result: report.result.map(encode),
            attempts: report.attempts,
            conflicts: report.conflicts,
        }
    }

    fn apply(self, cells: &mut [u32; 7], ops: &mut Vec<Event>) -> Result<u32, Error> {
        use Event::{Read, Write};
        match self {
            Replace | HalfWrite => {
                let old = cells[1];
                ops.extend([Read(1), Read(2), Write(1, 2)]);
                if matches!(self, HalfWrite) {
                    return Err(Error::Budget);
                }
                ops.push(Write(2, 20));
                cells[1..3].copy_from_slice(&[2, 20]);
                Ok(old)
            }
            Whole | Fields | AbortRead => {
                ops.extend([Read(1), Read(2)]);
                if matches!(self, AbortRead) {
                    Err(Error::Budget)
                } else {
                    Ok(cells[1])
                }
            }
            Revise | DiscardRevise => {
                ops.extend([Write(1, 2), Write(2, 20)]);
                if matches!(self, DiscardRevise) {
                    return Err(Error::Aborted(7));
                }
                ops.extend([
                    Read(1),
                    Read(2),
                    Write(2, 22),
                    Write(1, 3),
                    Read(1),
                    Read(2),
                ]);
                cells[1..3].copy_from_slice(&[3, 22]);
                Ok(3)
            }
            Connect => {
                cells[0] = 1;
                cells[3] = 1;
                ops.extend([Write(0, 1), Write(3, 1), Read(0), Read(3), Read(1), Read(2)]);
                Ok(cells[1])
            }
            Follow => {
                // Only Connect can precede Follow, and it keeps the first root.
                let next = cells[3];
                let slot = if next == 1 { 1 } else { 4 };
                ops.extend([Read(0), Read(3), Write(0, next), Read(slot), Read(slot + 1)]);
                cells[0] = next;
                Ok(cells[slot])
            }
        }
    }
}

impl Scenario<7> for Pair {
    fn name(self) -> &'static str {
        self.0
    }
    fn initial(self) -> [u32; 7] {
        [1, 1, 10, 2, 4, 40, 1]
    }
    fn max_ops(self) -> usize {
        match self.1[0] {
            Replace => 4,
            HalfWrite => 3,
            Revise => 8,
            DiscardRevise => 2,
            Connect => 6,
            _ => unreachable!(),
        }
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 7]) {
        let db = from_snapshot(self.initial(), || {
            Stm::<Fixture<B>, 7>::with_typed_arena::<2, Node>(0).unwrap()
        });
        let reports = drive(&|id| self.1[id].execute(&db));
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<7>) -> bool {
        serial(self.initial(), run, |order| {
            let mut cells = self.initial();
            for id in order {
                let mut next = cells;
                let mut ops = Vec::new();
                let expected = self.1[id].apply(&mut next, &mut ops);
                let calls: Vec<_> = run
                    .events(id)
                    .filter(|e| matches!(e, Event::Read(_) | Event::Write(..)))
                    .collect();
                if !ops.starts_with(&calls) || !report_matches(run, id, expected) {
                    return false;
                }
                if run.reports[id].conflicts == 0 && calls != ops {
                    return false;
                }
                if run.reports[id].result.is_ok() {
                    cells = next;
                }
            }
            cells == run.values && run.reports.iter().any(|r| r.conflicts == 0)
        })
    }
}

#[test]
fn both_serial_orders_cover_all_paths() {
    fn check<B: Backend>() {
        for &case in CASES {
            for first in ["0", "1"] {
                let result = run::<B, _>(case, first, None);
                assert_eq!(result.switches, 0);
                assert_eq!(result.failure(case), None, "{case:?} {result:?}");
                assert!(result.reports.iter().all(|r| r.conflicts == 0));
            }
        }
    }
    check::<Global<Recorder>>();
    check::<ModelTl2<Recorder>>();
    check::<ModelNorec<Recorder>>();
}

#[test]
fn replacement_between_field_responses_cannot_expose_a_mixed_pair() {
    fn check<B: Backend>(exclusive: bool) {
        for &case in CASES.iter().filter(|c| matches!(c.1, [Replace, _])) {
            // Derive a schedule from actual SPI boundaries, independent of
            // how many loads each backend needs to deliver the first field.
            let reader = run::<B, _>(case, "1", None);
            let first = reader
                .trace
                .iter()
                .position(|&e| e == (1, Event::ReadOut(Ok(1))))
                .unwrap();
            let prefix = format!("{}0", &reader.choices[..=first]);
            let result = run::<B, _>(case, &prefix, None);
            assert_eq!(result.failure(case), None, "{case:?} {result:?}");
            let observed: Vec<_> = result
                .events(1)
                .filter_map(|e| match e {
                    Event::ReadOut(Ok(v)) => Some(v),
                    _ => None,
                })
                .collect();
            if exclusive {
                assert_eq!(result.reports[0].conflicts, 1);
                assert_eq!(observed, [1, 10]);
            } else {
                assert_eq!(result.reports[0].result, Ok(1));
                assert_eq!(result.reports[1].conflicts, 1);
                assert_eq!(observed, [1]);
            }
        }
    }
    check::<Global<Recorder>>(true);
    check::<ModelTl2<Recorder>>(false);
    check::<ModelNorec<Recorder>>(false);
}
