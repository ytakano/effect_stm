use super::*;
use stm_workloads::explicit::quota::{
    Admission, Context, Layout, Request, Stm, audited, record, reserve, reserve_scalar,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quota {
    Reserve,
    Scalar,
    Audited,
    Record,
}
use Quota::*;
pub(super) const CASES: &[Quota] = &[Reserve, Scalar, Audited, Record];

// The scheduler stores u32 reports. Reserve MAX for Insufficient and make
// even an erroneous Granted { remaining: MAX } distinguishable from it.
const INSUFFICIENT: u32 = u32::MAX;
fn encode<T>(report: Report<T>, value: impl FnOnce(T) -> u32) -> Report<u32> {
    Report {
        result: report.result.map(value),
        attempts: report.attempts,
        conflicts: report.conflicts,
    }
}

impl Scenario<2> for Quota {
    fn name(self) -> &'static str {
        match self {
            Reserve => "quota-reserve",
            Scalar => "quota-scalar",
            Audited => "quota-audited",
            Record => "quota-record",
        }
    }
    fn initial(self) -> [u32; 2] {
        [100, 7]
    }
    fn max_ops(self) -> usize {
        match self {
            Reserve | Scalar => 2,
            Audited => 4,
            Record => 1,
        }
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 2]) {
        let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>(self.initial())).unwrap();
        let reports = drive(&|id| {
            let mut cx = Context::<_, 2, 2>::new();
            let policy = Policy::max_attempts(1).unwrap();
            let capacity = db.values().at(0).unwrap();
            let req = Request {
                bytes: [60, 96][id],
                own_size: 4,
            };
            let report = match self {
                Scalar if id == 1 => {
                    return reserve_scalar::bind(&db, capacity, req.bytes, req.own_size)
                        .unwrap()
                        .run(&mut cx, policy);
                }
                Reserve | Scalar => reserve::bind(&db, capacity, req)
                    .unwrap()
                    .run(&mut cx, policy),
                Audited => audited::bind(&db, capacity, db.values().at(1).unwrap(), req, id == 1)
                    .unwrap()
                    .run(&mut cx, policy),
                Record => {
                    let result = [
                        Admission::Granted { remaining: 36 },
                        Admission::Insufficient,
                    ][id];
                    return encode(
                        record::bind(&db, capacity, result)
                            .unwrap()
                            .run(&mut cx, policy),
                        u32::from,
                    );
                }
            };
            encode(report, |value| match value {
                Admission::Granted { remaining } => remaining.min(INSUFFICIENT - 1),
                Admission::Insufficient => INSUFFICIENT,
            })
        });
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<2>) -> bool {
        if self == Record
            && run
                .events(1)
                .any(|e| matches!(e, Event::Read(_) | Event::Write(..)))
        {
            return false;
        }
        serial(self.initial(), run, |order| {
            let mut cells = self.initial();
            for id in order {
                let mut next = cells;
                let expected = if self == Record {
                    if id == 0 {
                        next[0] = 36;
                    }
                    Ok(u32::from(id == 0))
                } else {
                    if self == Audited {
                        next[1] += 1;
                    }
                    let scalar = self == Scalar && id == 1;
                    if let Some(left) = cells[0].checked_sub([64, 100][id]) {
                        next[0] = left;
                        Ok(if scalar { 1 } else { left })
                    } else if self == Audited && id == 1 {
                        Err(Error::Aborted(7))
                    } else {
                        Ok(if scalar { 0 } else { INSUFFICIENT })
                    }
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
                // Insufficient commits the counter. Abort and conflicts
                // discard every buffered update, including that increment.
                if run.reports[id].result.is_ok() {
                    cells = next;
                }
            }
            run.values == cells && run.reports.iter().any(|r| r.result.is_ok())
        })
    }
}
