use super::*;
use stm_workloads::explicit::integers::{
    Context, Layout, Number, Op, Signed32, Signed64, Stm, Unsigned64, Width, convert, signed32,
    signed64, unsigned64,
};

#[derive(Clone, Copy, Debug)]
enum Job {
    Shift32,
    Rem32,
    Shift64,
    Rem64,
    Add64,
    Overflow,
    Widen,
    OutOfRange,
    CutBudget,
}
use Job::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct Pair(&'static str, [Job; 2]);

pub(super) const CASES: &[Pair] = &[
    Pair("integers-i32-rem", [Shift32, Rem32]),
    Pair("integers-i64-rem", [Shift64, Rem64]),
    Pair("integers-u64-add", [Add64, Overflow]),
    Pair("integers-cast", [Widen, OutOfRange]),
    Pair("integers-budget", [Widen, CutBudget]),
    Pair("integers-writers", [Shift64, Add64]),
];

// The scheduler stores u32 reports. Compare the full typed value before
// reducing a successful report to a single pass/fail bit.
fn checked<T: Eq>(report: Report<T>, expected: T) -> Report<u32> {
    Report {
        result: report.result.map(|value| u32::from(value == expected)),
        attempts: report.attempts,
        conflicts: report.conflicts,
    }
}

impl Job {
    fn expected(self) -> Result<u32, Error> {
        match self {
            Shift32 | Shift64 | Add64 | Widen => Ok(1),
            Rem32 | Rem64 | Overflow | OutOfRange => Err(Error::Arithmetic),
            CutBudget => Err(Error::Budget),
        }
    }

    fn execute<B: Backend>(self, db: &Stm<B, 1>) -> Report<u32> {
        let mut cx = Context::<_, 1, 1>::new();
        let p = Policy::max_attempts(1).unwrap();
        let marker = db.values().at(0).unwrap();
        match self {
            Shift32 | Rem32 => {
                let op = if matches!(self, Shift32) {
                    Op::Shr
                } else {
                    Op::Rem
                };
                checked(
                    signed32::bind(db, marker, op, i32::MIN, -1, 31)
                        .unwrap()
                        .run(&mut cx, p),
                    Signed32 {
                        value: -1,
                        less: true,
                        equal: false,
                    },
                )
            }
            Shift64 | Rem64 => {
                let (op, b) = if matches!(self, Shift64) {
                    (Op::Shr, i64::MIN)
                } else {
                    (Op::Rem, -1)
                };
                checked(
                    signed64::bind(db, marker, op, i64::MIN, b, 1)
                        .unwrap()
                        .run(&mut cx, p),
                    Signed64 {
                        value: -(1 << 62),
                        less: false,
                        equal: true,
                    },
                )
            }
            Add64 | Overflow => {
                let a = if matches!(self, Add64) {
                    u64::MAX - 1
                } else {
                    u64::MAX
                };
                checked(
                    unsigned64::bind(db, marker, Op::Add, a, 1, 0)
                        .unwrap()
                        .run(&mut cx, p),
                    Unsigned64 {
                        value: u64::MAX,
                        less: false,
                        equal: false,
                    },
                )
            }
            Widen | OutOfRange | CutBudget => {
                // Stop after read, xor and write, before the invalid conversion.
                let p = if matches!(self, CutBudget) {
                    p.with_instruction_budget(3)
                } else {
                    p
                };
                let source = if matches!(self, Widen) {
                    Number::I32 { n: i32::MIN }
                } else {
                    Number::U64 { n: 1 << 63 }
                };
                checked(
                    convert::bind(db, marker, source, Width::I64)
                        .unwrap()
                        .run(&mut cx, p),
                    Number::I64 { n: -2_147_483_648 },
                )
            }
        }
    }
}

// The prefix checker has already validated the SPI protocol and read
// observations. Require the flip even on paths ending in Arithmetic or Budget.
fn logged_flip(run: &Run<1>, id: usize, marker: u32, commit: bool) -> bool {
    let mut events = run.events(id).filter(|e| !matches!(e, Event::Atomic(_)));
    if matches!(events.nth(1), Some(Event::Began(Err(_)))) {
        return true;
    }
    if events.next() != Some(Event::Read(0)) {
        return false;
    }
    if matches!(events.next(), Some(Event::ReadOut(Err(_)))) {
        return true;
    }
    events.next() == Some(Event::Write(0, marker ^ 1))
        && events.next() == Some(Event::Wrote(Ok(())))
        && events.next() == Some(if commit { Event::Commit } else { Event::Abort })
}

impl Scenario<1> for Pair {
    fn name(self) -> &'static str {
        self.0
    }
    fn initial(self) -> [u32; 1] {
        [0x8000_0001]
    }
    fn max_ops(self) -> usize {
        2
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 1]) {
        let db = Stm::<B>::with_layout(Layout::fixed::<u32, 1>(self.initial())).unwrap();
        let reports = drive(&|id| self.1[id].execute(&db));
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<1>) -> bool {
        serial(self.initial(), run, |order| {
            let [mut marker] = self.initial();
            for id in order {
                let expected = self.1[id].expected();
                if !report_matches(run, id, expected)
                    || !logged_flip(run, id, marker, expected.is_ok())
                {
                    return false;
                }
                if run.reports[id].result.is_ok() {
                    marker ^= 1;
                }
            }
            // A writer may lose begin to a worker that subsequently aborts.
            run.values == [marker] && run.reports.iter().any(|r| r.conflicts == 0)
        })
    }
}

#[test]
fn both_serial_orders_reach_every_outcome_without_conflicts() {
    fn check_orders<B: Backend>() {
        for &case in CASES {
            for first in ["0", "1"] {
                let result = run::<B, _>(case, first, None);
                assert_eq!(result.switches, 0);
                assert_eq!(result.failure(case), None, "{case:?} {result:?}");
                assert!(result.reports.iter().all(|r| r.conflicts == 0));
            }
        }
    }
    check_orders::<Global<Recorder>>();
    check_orders::<ModelTl2<Recorder>>();
    check_orders::<ModelNorec<Recorder>>();
}
