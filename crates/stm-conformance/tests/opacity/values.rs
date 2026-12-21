use super::*;
use stm_workloads::explicit::values::{Context, Layout, Stm, Update, advance, enable, scatter};

#[derive(Clone, Copy, Debug)]
pub(super) struct Change(bool);

pub(super) const CASES: &[Change] = &[Change(true), Change(false)];

#[derive(Clone, Copy, Debug)]
pub(super) struct Scatter(u32);

pub(super) const SCATTER: &[Scatter] = &[Scatter(0), Scatter(2)];

impl Scenario<2> for Scatter {
    fn name(self) -> &'static str {
        if self.0 == 0 {
            "scatter-alias"
        } else {
            "scatter-bounds"
        }
    }
    fn initial(self) -> [u32; 2] {
        [5, 7]
    }
    fn max_ops(self) -> usize {
        3
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 2]) {
        let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>(self.initial())).unwrap();
        let reports = drive(&|id| {
            let x = Update {
                next: if id == 0 { 1 } else { self.0 },
                enabled: id == 1,
            };
            let r = scatter::bind(&db, db.values().slice(0).unwrap(), x)
                .unwrap()
                .run(
                    &mut Context::<_, 1, 2>::new(),
                    Policy::max_attempts(1).unwrap(),
                );
            Report {
                result: r.result.map(u32::from),
                attempts: r.attempts,
                conflicts: r.conflicts,
            }
        });
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<2>) -> bool {
        serial(self.initial(), run, |order| {
            let mut cells = self.initial();
            for id in order {
                let expected = if id == 1 && self.0 == 2 {
                    Err(Error::OutOfBounds)
                } else {
                    Ok(u32::from(cells[0] != 0))
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
                if run.reports[id].result.is_ok() {
                    cells = if id == 0 { [0, 2] } else { [2, cells[1]] };
                }
            }
            run.values == cells
        })
    }
}

impl Scenario<1> for Change {
    fn name(self) -> &'static str {
        if self.0 {
            "advance-enable"
        } else {
            "advance-discard"
        }
    }
    fn initial(self) -> [u32; 1] {
        [0]
    }
    fn max_ops(self) -> usize {
        4
    }

    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 1]) {
        let db = Stm::<B>::with_layout(Layout::fixed::<u32, 1>(self.initial())).unwrap();
        let reports = drive(&|id| {
            let p = Policy::max_attempts(1).unwrap();
            let mut cx = Context::<_, 1, 1>::new();
            let slot = db.values().at(0).unwrap();
            if id == 0 {
                let x = Update {
                    next: 40,
                    enabled: true,
                };
                let r = advance::bind(&db, slot, x).unwrap().run(&mut cx, p);
                Report {
                    result: r.result.map(|v| {
                        if v.current == 42 && v.enabled {
                            v.previous
                        } else {
                            u32::MAX
                        }
                    }),
                    attempts: r.attempts,
                    conflicts: r.conflicts,
                }
            } else {
                let r = enable::bind(&db, slot, true, self.0)
                    .unwrap()
                    .run(&mut cx, p);
                Report {
                    result: r.result.map(u32::from),
                    attempts: r.attempts,
                    conflicts: r.conflicts,
                }
            }
        });
        (reports, db.into_values())
    }

    fn valid(self, run: &Run<1>) -> bool {
        serial(self.initial(), run, |order| {
            let mut value = 0;
            for id in order {
                let expected = match id {
                    0 => Ok(value),
                    _ if self.0 => Ok(u32::from(value != 0)),
                    _ => Err(Error::WouldBlock),
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
                if run.reports[id].result.is_ok() {
                    value = if id == 0 { 42 } else { 1 };
                }
            }
            run.values == [value]
        })
    }
}
