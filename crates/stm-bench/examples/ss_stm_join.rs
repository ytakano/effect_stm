//! Host-only evaluation of admission after a real conflict and partial aggregation.
#![forbid(unsafe_code)]

use gate::{Gate, Role};
use stm::{Error, Policy, Report};
use stm_backends::SsStmDouble;

include!(concat!(env!("OUT_DIR"), "/join_transfer.rs"));

#[path = "ss_stm_join/experiment.rs"]
mod experiment;
#[path = "ss_stm_join/gate.rs"]
mod gate;
#[cfg(test)]
#[path = "ss_stm_join/pair_tests.rs"]
mod pair_tests;

const CELLS: usize = 32;
type DB = bank::Stm<SsStmDouble, CELLS>;
type Context = bank::Context<SsStmDouble, 3, 3>;

fn database(initial: [u32; CELLS]) -> DB {
    bank::Stm::<SsStmDouble>::with_layout(bank::Layout::fixed(initial)).unwrap()
}

#[derive(Clone, Copy, Debug)]
struct Request {
    from: usize,
    to: usize,
    amount: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Direct,
    Split,
    Spin,
    Delegate,
    Fuse,
    Late,
    Hybrid,
    W2,
    W4,
    W8,
    Keep2,
    Keep3,
}

impl Mode {
    fn width(self) -> Option<usize> {
        match self {
            Self::W2 => Some(2),
            Self::W4 => Some(4),
            Self::W8 | Self::Keep2 | Self::Keep3 => Some(8),
            _ => None,
        }
    }

    fn turns(self) -> usize {
        match self {
            Self::Keep2 => 2,
            Self::Keep3 => 3,
            _ => 1,
        }
    }

    fn fuses(self) -> bool {
        matches!(self, Self::Fuse | Self::Late | Self::Hybrid)
    }

    // Admission guarantees at least one attempt after the first conflict.
    fn pair_budget(self, remaining: u32) -> (u32, u32) {
        let paired = if self == Self::Hybrid { 1 } else { remaining };
        (paired, remaining - paired)
    }
}

// Only the two fixed DSL modules below enter the gate. Each generated call
// owns its complete retry loop and releases the attempt before returning.
trait Workload: Sync {
    type Context: Send;
    const CELLS: usize;

    fn context() -> Self::Context;
    fn read_only(_r: Request) -> bool {
        false
    }
    fn eligible(first: &Report<u32>, limit: u32) -> bool;
    fn single(&self, cx: &mut Self::Context, r: Request, attempts: u32) -> Report<u32>;
    fn pair(
        &self,
        cx: &mut Self::Context,
        mode: Mode,
        r: Request,
        s: Request,
        attempts: u32,
    ) -> [Report<u32>; 2];
}

impl Workload for DB {
    type Context = Context;
    const CELLS: usize = CELLS;

    fn context() -> Context {
        Context::new()
    }

    fn eligible(first: &Report<u32>, limit: u32) -> bool {
        gate::eligible(first, limit)
    }

    fn single(&self, cx: &mut Context, r: Request, attempts: u32) -> Report<u32> {
        single(self, cx, r, attempts)
    }

    fn pair(
        &self,
        cx: &mut Context,
        mode: Mode,
        r: Request,
        s: Request,
        attempts: u32,
    ) -> [Report<u32>; 2] {
        pair(self, cx, mode, r, s, attempts)
    }
}

fn single(db: &DB, cx: &mut Context, r: Request, attempts: u32) -> Report<u32> {
    bank::transfer::bind(
        db,
        db.values().at(r.from).unwrap(),
        db.values().at(r.to).unwrap(),
        r.amount,
    )
    .unwrap()
    .run(cx, Policy::max_attempts(attempts).unwrap())
}

fn run_pair<const N: usize, const R: usize, const W: usize>(
    db: &bank::Stm<SsStmDouble, N>,
    cx: &mut bank::Context<SsStmDouble, R, W>,
    mode: Mode,
    slots: [usize; 3],
    [a, b]: [u32; 2],
    policy: Policy,
) -> Report<bank::Pair> {
    let [from0, from1, to] = slots.map(|i| db.values().at(i).unwrap());
    match mode {
        Mode::Fuse => bank::pair::bind(db, from0, from1, to, a, b)
            .unwrap()
            .run(cx, policy),
        Mode::Late | Mode::Hybrid => bank::pair_late::bind(db, from0, from1, to, a, b)
            .unwrap()
            .run(cx, policy),
        _ => unreachable!("expected a fused mode"),
    }
}

fn pair(
    db: &DB,
    cx: &mut Context,
    mode: Mode,
    r: Request,
    s: Request,
    attempts: u32,
) -> [Report<u32>; 2] {
    if r.to != s.to || r.from == s.from || r.from == r.to || s.from == s.to {
        return [single(db, cx, r, attempts), single(db, cx, s, attempts)];
    }
    let (paired, reserve) = mode.pair_budget(attempts);
    let report = run_pair(
        db,
        cx,
        mode,
        [r.from, s.from, r.to],
        [r.amount, s.amount],
        Policy::max_attempts(paired).unwrap(),
    );
    finish_pair(db, cx, [r, s], reserve, report)
}

fn finish_pair(
    db: &DB,
    cx: &mut Context,
    requests: [Request; 2],
    reserve: u32,
    report: Report<bank::Pair>,
) -> [Report<u32>; 2] {
    // Only Hybrid reserves attempts. A shared conflict published nothing,
    // so both calls can spend that reserve independently in leader order.
    if reserve > 0 && matches!(report.result, Err(Error::RetryLimit { .. })) {
        return requests.map(|r| {
            let mut next = single(db, cx, r, reserve);
            next.attempts += report.attempts;
            next.conflicts += report.conflicts;
            next
        });
    }

    // Logical failures belong to one request. A failed physical transaction
    // publishes neither debit, so its error belongs to both requests.
    let results = match report.result {
        Ok(p) => [(p.status0, p.left0), (p.status1, p.left1)].map(|(status, left)| match status {
            0 => Ok(left),
            2 => Err(Error::Aborted(2)),
            3 => Err(Error::Arithmetic),
            _ => unreachable!("unknown generated status"),
        }),
        Err(error) => [Err(error); 2],
    };
    results.map(|result| Report {
        result,
        attempts: report.attempts,
        conflicts: report.conflicts,
    })
}

fn main() -> Result<(), &'static str> {
    experiment::run()
}

#[test]
fn hybrid_reserves_all_but_one_retry_for_each_individual_transfer() {
    for limit in [2, 3, 8, 16, u32::MAX] {
        let remaining = limit - 1;
        assert_eq!(Mode::Hybrid.pair_budget(remaining), (1, limit - 2));
        for mode in [Mode::Late, Mode::Fuse] {
            assert_eq!(mode.pair_budget(remaining), (remaining, 0));
        }
    }
}

#[test]
fn dispatch_matches_serial_for_aliases_distinct_destinations_and_overflow() {
    for (a, b, to, other) in [
        (0, 0, 2, 2),
        (0, 1, 0, 0),
        (0, 1, 1, 1),
        (0, 1, 2, 3),
        (0, 1, 2, 2),
    ] {
        for credit in [10, u32::MAX - 4, u32::MAX - 1] {
            let mut initial = [10; CELLS];
            initial[2] = credit;
            let serial = database(initial);
            let mut cx = Context::new();
            let r = Request {
                from: a,
                to,
                amount: 4,
            };
            let s = Request {
                from: b,
                to: other,
                amount: 1,
            };
            let expected = [r, s].map(|req| single(&serial, &mut cx, req, 2));
            let values = serial.into_values();
            for mode in [Mode::Fuse, Mode::Late, Mode::Hybrid] {
                let fused = database(initial);
                assert_eq!(pair(&fused, &mut cx, mode, r, s, 2), expected);
                assert_eq!(fused.into_values(), values);
            }
        }
    }
}
