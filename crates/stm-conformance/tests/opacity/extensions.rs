//! The same scheduler and prefix oracle as C05-C07, with an additional
//! check of the transaction's public result and the complete physical state.
use super::*;
use stm_workloads::explicit::bits;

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
        let db =
            bits::Stm::<B>::with_layout(bits::Layout::fixed::<u32, 1>(self.initial())).unwrap();
        let reports = drive(&|_| {
            bits::bit_flip::bind(&db, db.values().at(0).unwrap(), 31)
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

#[path = "nodes.rs"]
mod nodes;

#[path = "pools.rs"]
mod pools;

#[path = "workers.rs"]
mod workers;

#[path = "structures.rs"]
mod structures;

#[path = "values.rs"]
mod values;

#[path = "quota.rs"]
mod quota;

#[path = "integers.rs"]
mod integers;

#[path = "readings.rs"]
mod readings;

#[path = "chains.rs"]
mod chains;

#[path = "catalog.rs"]
mod catalog;

#[path = "samples.rs"]
mod samples;

pub(super) fn check<B: Backend>() {
    samples::check::<B>();
    exhaust::<B, _>("catalog-", catalog::CASES);
    exhaust::<B, _>("chains-", chains::CASES);
    exhaust::<B, _>("chains-stack-", chains::STACKS);
    exhaust::<B, _>("readings-", readings::CASES);
    exhaust::<B, _>("integers-", integers::CASES);
    exhaust::<B, _>("quota-", quota::CASES);
    exhaust::<B, _>("values-", values::CASES);
    exhaust::<B, _>("scatter-", values::SCATTER);
    exhaust::<B, _>("structures-", structures::CASES);
    exhaust::<B, _>("workers-", workers::CASES);
    exhaust::<B, _>("pools-", pools::CASES);
    exhaust::<B, _>("words-", pools::WORDS);
    exhaust::<B, _>("nodes-", nodes::CASES);
    exhaust::<B, _>("bits-", &[Flip]);
    exhaust::<B, _>("ring-", QUEUES);
    exhaust::<B, _>("loops-", &[SumFill]);
}

pub(super) fn replay<B: Backend>(name: &str, choices: &str) {
    if name.starts_with("samples-") {
        return samples::replay::<B>(name, choices);
    }
    if let Some(&case) = catalog::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = chains::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = chains::STACKS.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = readings::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = integers::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = quota::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = values::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = values::SCATTER.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = structures::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = workers::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = pools::WORDS.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = pools::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = nodes::CASES.iter().find(|case| case.name() == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&q) = QUEUES.iter().find(|q| q.name() == name) {
        return replay_one::<B, _>(q, choices);
    }
    if name == SumFill.name() {
        return replay_one::<B, _>(SumFill, choices);
    }
    assert_eq!(name, Flip.name(), "unknown case");
    replay_one::<B, _>(Flip, choices);
}

// A serial order must respect non-overlapping requests. In addition to
// prefix opacity, check public outcomes (including WouldBlock), and the
// final store against a model that is independent of the issued SPI calls.
fn serial<const N: usize>(
    initial: [u32; N],
    run: &Run<N>,
    mut accepts: impl FnMut([usize; 2]) -> bool,
) -> bool {
    [[0, 1], [1, 0]]
        .into_iter()
        .any(|order| history::ordered(initial, &run.trace, run.values, order[0]) && accepts(order))
}

#[path = "../oracle/ring.rs"]
mod fifo;
use stm_workloads::explicit::ring;

#[derive(Clone, Copy, Debug)]
struct Queue(&'static str, [u32; 5]);

const QUEUES: &[Queue] = &[
    Queue("ring-empty", [0, 0, 0, 2, 2]),
    Queue("ring-full", [0, 11, 22, 1, 0]),
    Queue("ring-wrap", [0, 0, 22, 2, 0]),
];

impl Scenario<5> for Queue {
    fn name(self) -> &'static str {
        self.0
    }
    fn initial(self) -> [u32; 5] {
        self.1
    }
    fn max_ops(self) -> usize {
        4
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 5]) {
        let db =
            ring::Stm::<B>::with_layout(ring::Layout::fixed::<u32, _>(self.initial())).unwrap();
        let reports = drive(&|id| {
            let mut cx = ring::Context::<_, 3, 2>::new();
            let policy = Policy::max_attempts(1).unwrap();
            let q = db.values().slice(0).unwrap();
            let head = db.values().at(3).unwrap();
            let tail = db.values().at(4).unwrap();
            if id == 0 {
                ring::enqueue3::bind(&db, q, head, tail, 99)
                    .unwrap()
                    .run(&mut cx, policy)
            } else {
                ring::dequeue3::bind(&db, q, head, tail)
                    .unwrap()
                    .run(&mut cx, policy)
            }
        });
        (reports, db.into_values())
    }

    fn valid(self, run: &Run<5>) -> bool {
        serial(self.initial(), run, |order| {
            let mut model = fifo::Ring::new(self.initial());
            for id in order {
                let expected = if run.reports[id].conflicts == 0 {
                    model.apply((id == 0).then_some(99))
                } else {
                    Ok(0)
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
            }
            run.values == model.cells
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct SumFill;

impl Scenario<8> for SumFill {
    fn name(self) -> &'static str {
        "sum8-fill8"
    }
    fn initial(self) -> [u32; 8] {
        [0; 8]
    }
    fn max_ops(self) -> usize {
        8
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 8]) {
        use stm_workloads::explicit::loops;
        let db =
            loops::Stm::<B>::with_layout(loops::Layout::fixed::<u32, _>(self.initial())).unwrap();
        let reports = drive(&|id| {
            let mut cx = loops::Context::<_, 8, 8>::new();
            let p = Policy::max_attempts(1).unwrap();
            let a = db.values().slice(0).unwrap();
            if id == 0 {
                loops::sum8::bind(&db, a).unwrap().run(&mut cx, p)
            } else {
                loops::fill8::bind(&db, a, 1).unwrap().run(&mut cx, p)
            }
        });
        (reports, db.into_values())
    }

    fn valid(self, run: &Run<8>) -> bool {
        serial(self.initial(), run, |order| {
            let mut cells = self.initial();
            for id in order {
                let result = if id == 0 {
                    cells.iter().sum()
                } else {
                    if run.reports[id].conflicts == 0 {
                        cells = [1, 2, 3, 4, 5, 6, 7, 8];
                    }
                    8
                };
                if !report_matches(run, id, Ok(result)) {
                    return false;
                }
            }
            run.values == cells
        })
    }
}
