//! Explore a fresh store for each schedule. Non-atomic SPI calls and
//! responses also get their own steps, so workers can overlap a pending
//! commit or preempt immediately after its final release.

use super::*;
use std::{
    fs,
    io::{BufWriter, Write},
    path::Path,
};
use stm::Fault;

const LIMIT: usize = 2;

#[derive(Clone, Copy)]
struct Case(&'static str, [u32; 2], [Program; 2]);

const CASES: &[Case] = &[
    Case("c05", [0, 0], [Inc, Inc]),
    Case("c06", [1, 1], [Skew(0), Skew(1)]),
    Case("c07", [60, 40], [Publish(30), Sum(false)]),
    Case("c07-reverse", [30, 70], [Publish(60), Sum(false)]),
    Case("c07-abort", [60, 40], [Publish(30), Sum(true)]),
    Case("read-abort", [60, 40], [Sum(false), Discard]),
];

#[derive(Debug, Eq, PartialEq)]
struct Run {
    trace: Vec<(usize, Event)>,
    choices: String,
    values: [u32; 2],
    reports: [Report<u32>; 2],
    switches: usize,
}

// The history checker validates the SPI protocol first. Then independently
// match each generated request's report to its terminal response and fault.
fn matches_report(
    program: Program,
    events: impl Iterator<Item = Event>,
    report: &Report<u32>,
) -> bool {
    let mut fault = None;
    let mut operations = 0;
    let mut last_write = None;
    for event in events {
        match event {
            Event::Read(_) => operations += 1,
            Event::Write(_, value) => {
                operations += 1;
                last_write = Some(value);
            }
            Event::ReadOut(Err(e)) | Event::Wrote(Err(e)) => fault = Some(e),
            Event::Began(Err(e)) | Event::Committed(Err(e)) => fault = Some(e),
            Event::Committed(Ok(())) => {
                return operations <= 3
                    && program.accepts(report)
                    && report.result.is_ok()
                    && (!matches!(program, Inc) || report.result.ok() == last_write);
            }
            _ => {}
        }
        if event.terminal() {
            return operations <= 3
                && program.accepts(report)
                && match fault {
                    Some(Fault::Conflict(last)) => report.result == Err(Error::RetryLimit { last }),
                    None => report.result == Err(Error::Aborted(7)),
                    _ => false,
                };
        }
    }
    false
}

impl Run {
    fn failure(&self, Case(_, initial, programs): Case) -> Option<usize> {
        history::failure(initial, &self.trace, Some(self.values)).or_else(|| {
            let valid = programs.into_iter().enumerate().all(|(id, program)| {
                let events = self
                    .trace
                    .iter()
                    .filter_map(|&(worker, e)| (id == worker).then_some(e));
                matches_report(program, events, &self.reports[id])
            });
            // The reports are checked after the final store.
            (!valid).then_some(self.trace.len() + 2)
        })
    }
}

#[test]
fn terminal_responses_reject_mismatched_reports() {
    use Event::*;
    let validation = Fault::Conflict(ConflictReason::Validation);
    let mut report = Report {
        attempts: 1,
        conflicts: 1,
        result: Err(Error::RetryLimit {
            last: ConflictReason::Validation,
        }),
    };
    for events in [
        vec![Began(Err(validation))],
        vec![Committed(Err(validation))],
        vec![ReadOut(Err(validation)), Aborted],
        vec![Wrote(Err(validation)), Aborted],
    ] {
        assert!(matches_report(Sum(true), events.iter().copied(), &report));
        let wrong = Report {
            result: Err(Error::RetryLimit {
                last: ConflictReason::Read,
            }),
            ..report
        };
        assert!(!matches_report(Sum(true), events.into_iter(), &wrong));
    }
    assert!(!matches_report(
        Sum(false),
        [Committed(Ok(()))].into_iter(),
        &report
    ));
    assert!(!matches_report(Sum(true), [Aborted].into_iter(), &report));
    report.result = Err(Error::Aborted(7));
    assert!(!matches_report(Sum(true), [Aborted].into_iter(), &report));
    report.conflicts = 0;
    assert!(matches_report(Sum(true), [Aborted].into_iter(), &report));
    assert!(!matches_report(
        Sum(true),
        [ReadOut(Err(validation)), Aborted].into_iter(),
        &report
    ));
    report.result = Ok(100);
    assert!(!matches_report(
        Sum(false),
        [Committed(Err(validation))].into_iter(),
        &report
    ));
}

fn run<B: Backend>(
    Case(_, initial, programs): Case,
    prefix: &str,
    mut branches: Option<&mut Vec<String>>,
) -> Run {
    let db = Db::<Observed<B>>::new(initial);
    let mut trace = Vec::new();
    let mut choices = String::new();
    let mut switches = 0;
    let reports = thread::scope(|s| {
        let worker = |program: Program| {
            let (gate, port) = Gate::new();
            let store = &db;
            let handle = s.spawn(move || port.run(|| program.run(store, &mut Cx::new(), 1)));
            (gate, handle)
        };
        let [(a, first), (b, second)] = programs.map(worker);
        let gates = [a, b];
        let mut prev = 0;
        let mut done = [false; 2];
        while done != [true; 2] {
            let forced = done[prev];
            let can_switch = !choices.is_empty() && !done[0] && !done[1];
            let default = if forced { 1 - prev } else { prev };
            let id = if let Some(next) = prefix.as_bytes().get(choices.len()) {
                assert!(matches!(next, b'0' | b'1'));
                usize::from(next - b'0')
            } else {
                // Only branch at new nodes. The default edge continues
                // this run; enqueue the other edge once for DFS replay.
                if (choices.is_empty() || (can_switch && switches < LIMIT))
                    && let Some(queue) = branches.as_deref_mut()
                {
                    queue.push(format!("{choices}{}", 1 - default));
                }
                default
            };
            assert!(!done[id], "replay selected a finished worker");
            if can_switch && prev != id {
                switches += 1;
                assert!(switches <= LIMIT);
            }
            let event = gates[id].next();
            done[id] = event.terminal();
            trace.push((id, event));
            choices.push(if id == 0 { '0' } else { '1' });
            prev = id;
        }
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert!(choices.starts_with(prefix));
    Run {
        trace,
        choices,
        values: db.into_values(),
        reports,
        switches,
    }
}

fn exhaustive<B: Backend>() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/stm-opacity");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{}.txt", B::ID));
    let mut log = BufWriter::new(fs::File::create(&file).unwrap());
    writeln!(log, "# {} SeqCst workers=2 cells=2 attempts=1 retries=0 max_reads_plus_writes=3 max_preemptions={LIMIT} forced_switches_excluded=true", B::ID).unwrap();
    let mut total = 0;
    let mut shortest = None;
    for &case @ Case(name, initial, programs) in CASES {
        let mut queue = vec![String::new()];
        let mut counts = [0; LIMIT + 1];
        writeln!(log, "# {name} initial={initial:?} programs={programs:?}").unwrap();
        while let Some(prefix) = queue.pop() {
            let result = run::<B>(case, &prefix, Some(&mut queue));
            let choices = &result.choices;
            writeln!(log, "{name} {choices}").unwrap();
            if let Some(n) = result.failure(case)
                && shortest.is_none_or(|previous| n < previous)
            {
                shortest = Some(n);
                let events = &result.trace[..n.min(result.trace.len())];
                let path = file.with_extension("failure.txt");
                fs::write(path, format!("{name} {choices}\nprefix={n} initial={initial:?} final={:?} reports={:?}\n{events:#?}\n", result.values, result.reports)).unwrap();
            }
            let count = &mut counts[result.switches];
            if *count == 0 {
                assert_eq!(run::<B>(case, choices, None), result);
            }
            *count += 1;
        }
        assert!(counts.iter().all(|&n| n > 0));
        let completed = counts.iter().sum::<usize>();
        writeln!(
            log,
            "# {name} completed={completed} by_preemptions={counts:?}"
        )
        .unwrap();
        total += completed;
    }
    writeln!(
        log,
        "# completed={total} cutoff=0 shortest_failure={shortest:?}"
    )
    .unwrap();
    log.flush().unwrap();
    assert_eq!(shortest, None, "see {}", file.display());
}

fn replay<B: Backend>() {
    let selection =
        std::env::var("STM_REPLAY").expect("set STM_REPLAY to one case and choice line");
    let (name, choices) = selection.trim().split_once(' ').unwrap();
    let &case = CASES.iter().find(|c| c.0 == name).expect("unknown case");
    let result = run::<B>(case, choices, None);
    eprintln!("{result:#?}");
    assert_eq!(result.choices, choices, "incomplete schedule");
    assert_eq!(result.failure(case), None);
}

#[test]
fn exhaustive_global() {
    exhaustive::<Global<Recorder>>();
}

#[test]
#[ignore = "manual replay of one line from target/stm-opacity/global-try.txt"]
fn replay_global() {
    replay::<Global<Recorder>>();
}

#[test]
fn exhaustive_tl2() {
    exhaustive::<ModelTl2<Recorder>>();
}

#[test]
#[ignore = "manual replay of one line from target/stm-opacity/tl2-bounded.txt"]
fn replay_tl2() {
    replay::<ModelTl2<Recorder>>();
}

#[test]
fn exhaustive_norec() {
    exhaustive::<ModelNorec<Recorder>>();
}

#[test]
#[ignore = "manual replay of one line from target/stm-opacity/norec-bounded.txt"]
fn replay_norec() {
    replay::<ModelNorec<Recorder>>();
}
