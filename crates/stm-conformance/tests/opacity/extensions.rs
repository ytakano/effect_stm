//! The same scheduler and prefix oracle as C05-C07, with an additional
//! check of the transaction's public result and the complete physical state.
use super::*;
use stm_workloads::bits;

fn report_matches<const N: usize>(run: &Run<N>, id: usize, expected: Result<u32, Error>) -> bool {
    let report = &run.reports[id];
    let mut fault = None;
    for event in run.events(id) {
        match event {
            Event::Began(Err(e))
            | Event::Committed(Err(e))
            | Event::Wrote(Err(e))
            | Event::ReadOut(Err(e)) => fault = Some(e),
            _ => {}
        }
        if event.terminal() {
            let result = match fault {
                Some(Fault::Conflict(last)) => Err(Error::RetryLimit { last }),
                None if expected.is_ok() == matches!(event, Event::Committed(Ok(()))) => expected,
                _ => return false,
            };
            return report
                == &Report {
                    result,
                    attempts: 1,
                    conflicts: u32::from(fault.is_some()),
                };
        }
    }
    false
}

#[derive(Clone, Copy, Debug)]
struct Flip;

impl Scenario<1> for Flip {
    fn name(self) -> &'static str {
        "bit-flip"
    }
    fn initial(self) -> [u32; 1] {
        [0]
    }
    fn max_ops(self) -> usize {
        2
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 1]) {
        let db = bits::Stm::<B, 1>::new(self.initial());
        let reports = drive(&|_| {
            bits::bit_flip::bind(&db, db.tvar(0).unwrap(), 31)
                .unwrap()
                .run(
                    &mut bits::Context::<_, 1, 1>::new(),
                    Policy::max_attempts(1).unwrap(),
                )
        });
        (reports, db.into_values())
    }

    fn valid(self, run: &Run<1>) -> bool {
        let mut successes = 0;
        let mut ones = 0;
        for id in 0..2 {
            let old = run.events(id).find_map(|e| match e {
                Event::ReadOut(Ok(word)) => Some(word >> 31),
                _ => None,
            });
            if !report_matches(run, id, Ok(old.unwrap_or(0))) {
                return false;
            }
            if let Ok(value) = run.reports[id].result {
                if old.is_none() {
                    return false;
                }
                successes += 1;
                ones += value;
            }
        }
        successes > 0 && ones == successes / 2 && run.values == [(successes % 2) << 31]
    }
}

pub(super) fn check<B: Backend>() {
    exhaust::<B, _>("bits-", &[Flip]);
}

pub(super) fn replay<B: Backend>(name: &str, choices: &str) {
    assert_eq!(name, Flip.name(), "unknown case");
    replay_one::<B, _>(Flip, choices);
}
