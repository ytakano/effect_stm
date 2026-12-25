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

#[derive(Clone, Copy, Debug)]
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
struct Run<const N: usize> {
    trace: Vec<(usize, Event)>,
    choices: String,
    values: [u32; N],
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
                    && (!matches!(program, Inc | RepeatInc) || report.result.ok() == last_write);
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

type Workers<'a> = &'a (dyn Fn(usize) -> Report<u32> + Sync + 'a);

trait Scenario<const N: usize>: std::fmt::Debug + Copy {
    fn name(self) -> &'static str;
    fn initial(self) -> [u32; N];
    fn max_ops(self) -> usize;
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; N]);
    fn valid(self, run: &Run<N>) -> bool;
}

impl Scenario<2> for Case {
    fn name(self) -> &'static str {
        self.0
    }
    fn initial(self) -> [u32; 2] {
        self.1
    }
    fn max_ops(self) -> usize {
        3
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 2]) {
        let db = ops::Stm::<B>::with_layout(ops::Layout::fixed(self.1)).unwrap();
        let reports = drive(&|id| self.2[id].run(&db, &mut Cx::new(), 1));
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<2>) -> bool {
        self.2
            .into_iter()
            .enumerate()
            .all(|(id, program)| matches_report(program, run.events(id), &run.reports[id]))
    }
}

impl<const N: usize> Run<N> {
    fn events(&self, id: usize) -> impl Iterator<Item = Event> + '_ {
        self.trace
            .iter()
            .filter_map(move |&(worker, e)| (id == worker).then_some(e))
    }

    fn failure(&self, case: impl Scenario<N>) -> Option<usize> {
        history::failure(case.initial(), &self.trace, Some(self.values)).or_else(|| {
            // Check the observed operation bound and reports after the final store.
            let bounded = (0..2).all(|id| {
                self.events(id)
                    .filter(|e| matches!(e, Event::Read(_) | Event::Write(..)))
                    .count()
                    <= case.max_ops()
            });
            (!(bounded && case.valid(self))).then_some(self.trace.len() + 2)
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

fn run<B: Backend, const N: usize>(
    case: impl Scenario<N>,
    prefix: &str,
    branches: Option<&mut Vec<String>>,
) -> Run<N> {
    let mut schedule = None;
    let (reports, values) = case.execute::<Observed<B>>(|request| {
        let (events, reports) = drive(prefix, branches, request);
        schedule = Some(events);
        reports
    });
    let Schedule {
        trace,
        choices,
        switches,
    } = schedule.unwrap();
    Run {
        trace,
        choices,
        values,
        reports,
        switches,
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Schedule {
    trace: Vec<(usize, Event)>,
    choices: String,
    switches: usize,
}

fn drive<T: Send>(
    prefix: &str,
    branches: Option<&mut Vec<String>>,
    request: &(dyn Fn(usize) -> T + Sync),
) -> (Schedule, [T; 2]) {
    drive_bounded(LIMIT, prefix, branches, request)
}

fn drive_bounded<T: Send>(
    limit: usize,
    prefix: &str,
    mut branches: Option<&mut Vec<String>>,
    request: &(dyn Fn(usize) -> T + Sync),
) -> (Schedule, [T; 2]) {
    let mut trace = Vec::new();
    let mut choices = String::new();
    let mut switches = 0;
    let reports = thread::scope(|s| {
        let worker = |id| {
            let (gate, port) = Gate::new();
            let handle = s.spawn(move || port.run(|| request(id)));
            (gate, handle)
        };
        let [(a, first), (b, second)] = [0, 1].map(worker);
        let gates = [a, b];
        let mut pending = Vec::new().into_iter();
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
                if (choices.is_empty() || (can_switch && switches < limit))
                    && let Some(queue) = branches.as_deref_mut()
                {
                    queue.push(format!("{choices}{}", 1 - default));
                }
                default
            };
            assert!(!done[id], "replay selected a finished worker");
            if can_switch && prev != id {
                switches += 1;
                assert!(switches <= limit);
            }
            // Until the next prescribed switch this worker runs alone.
            // Beyond the prefix the default edge continues it to completion.
            // Keep branching and recording at every individual step, and
            // replay one step at a time as an independent check of batching.
            let event = if branches.is_none() {
                gates[id].next()
            } else {
                if pending.len() == 0 {
                    let limit = prefix
                        .as_bytes()
                        .get(choices.len()..)
                        .and_then(|rest| rest.iter().position(|&b| b != b'0' + id as u8))
                        .unwrap_or(usize::MAX);
                    pending = gates[id].batch(limit).into_iter();
                } else {
                    assert_eq!(prev, id);
                }
                pending.next().unwrap()
            };
            done[id] = event.terminal();
            trace.push((id, event));
            choices.push(if id == 0 { '0' } else { '1' });
            prev = id;
        }
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert!(choices.starts_with(prefix));
    (
        Schedule {
            trace,
            choices,
            switches,
        },
        reports,
    )
}

#[path = "segmented.rs"]
mod segmented;

fn exhaust<B: Backend, const N: usize>(suite: &str, cases: &[impl Scenario<N>]) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/stm-opacity");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{suite}{}.txt", B::ID));
    let mut log = BufWriter::new(fs::File::create(&file).unwrap());
    writeln!(log, "# {} SeqCst workers=2 cells={N} attempts=1 retries=0 max_preemptions={LIMIT} forced_switches_excluded=true", B::ID).unwrap();
    let mut total = 0;
    let mut shortest = None;
    for &case in cases {
        let name = case.name();
        let initial = case.initial();
        let mut queue = vec![String::new()];
        let mut counts = [0; LIMIT + 1];
        writeln!(
            log,
            "# {name} initial={initial:?} programs={case:?} max_reads_plus_writes={}",
            case.max_ops()
        )
        .unwrap();
        while let Some(prefix) = queue.pop() {
            let result = run::<B, _>(case, &prefix, Some(&mut queue));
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
                assert_eq!(run::<B, _>(case, choices, None), result);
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
    if let Some(&case) = CASES.iter().chain(LOCKS).find(|c| c.0 == name) {
        replay_one::<B, _>(case, choices);
    } else if let Some(&case) = DEFERRED.iter().chain(OVERWRITES).find(|c| c.name() == name) {
        replay_one::<B, _>(case, choices);
    } else if let Some(&case) = VERSIONED.iter().find(|c| c.name() == name) {
        assert!(B::ID.starts_with("multiverse-"));
        replay_one::<B, _>(case, choices);
    } else {
        extensions::replay::<B>(name, choices);
    }
}

fn replay_one<B: Backend, const N: usize>(case: impl Scenario<N>, choices: &str) {
    let result = run::<B, _>(case, choices, None);
    eprintln!("{result:#?}");
    assert_eq!(result.choices, choices, "incomplete schedule");
    assert_eq!(result.failure(case), None);
}

#[path = "extensions.rs"]
mod extensions;

fn exhaustive<B: Backend>() {
    exhaust::<B, _>("", CASES);
    extensions::check::<B>();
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

#[cfg(feature = "version32")]
#[test]
fn exhaustive_ss_stm() {
    exhaustive::<stm_backends::v32::model::SsStm<Recorder>>();
}

#[cfg(feature = "version32")]
#[test]
#[ignore = "manual replay of one line from target/stm-opacity/ss-stm.txt"]
fn replay_ss_stm() {
    replay::<stm_backends::v32::model::SsStm<Recorder>>();
}

#[cfg(feature = "version32")]
#[test]
fn exhaustive_ss_stm_base() {
    exhaustive::<stm_backends::v32::model::SsStmBase<Recorder>>();
}

#[cfg(feature = "version32")]
#[test]
#[ignore = "manual replay of one line from target/stm-opacity/ss-stm-base.txt"]
fn replay_ss_stm_base() {
    replay::<stm_backends::v32::model::SsStmBase<Recorder>>();
}

#[test]
fn exhaustive_wide_ss_stm() {
    exhaustive::<stm_backends::model::SsStmWide<Recorder>>();
}

#[test]
#[ignore = "manual replay of one line from target/stm-opacity/ss-stm-64.txt"]
fn replay_wide_ss_stm() {
    replay::<stm_backends::model::SsStmWide<Recorder>>();
}

#[cfg(feature = "version-groups")]
#[test]
fn exhaustive_grouped_ss_stm() {
    exhaustive::<super::RecordedGroups>();
}

#[cfg(feature = "version-groups")]
#[test]
#[ignore = "manual replay of one line from target/stm-opacity/ss-stm-grouped-64.txt"]
fn replay_grouped_ss_stm() {
    replay::<super::RecordedGroups>();
}

#[cfg(feature = "version-groups")]
#[test]
fn grouped_ss_stm_replays_interrupted_reads_and_publication() {
    let case = *CASES.iter().find(|c| c.name() == "c07-abort").unwrap();
    let conflict = Error::RetryLimit {
        last: ConflictReason::Read,
    };
    // Switch after one or both observations, or between the two stores.
    // Derive cut points from the actual events, independent of step counts.
    for (first, cut, expected) in [
        (1, Event::ReadOut(Ok(60)), conflict),
        (1, Event::ReadOut(Ok(40)), Error::Aborted(7)),
        (0, Event::Atomic(Step::Store(30)), conflict),
    ] {
        let serial = run::<super::RecordedGroups, _>(case, &first.to_string(), None);
        assert_eq!(serial.failure(case), None);
        let at = serial
            .trace
            .iter()
            .position(|&e| e == (first, cut))
            .unwrap();
        let prefix = format!("{}{}", &serial.choices[..=at], 1 - first);
        let result = run::<super::RecordedGroups, _>(case, &prefix, Some(&mut Vec::new()));
        assert_eq!(result.failure(case), None);
        assert_eq!(result.values, [30, 70]);
        assert_eq!(result.reports[1].result, Err(expected));
        assert_eq!(
            run::<super::RecordedGroups, _>(case, &result.choices, None),
            result
        );
    }
}

#[test]
fn exhaustive_wide_ss_stm_base() {
    exhaustive::<stm_backends::model::SsStmBaseWide<Recorder>>();
}

#[test]
#[ignore = "manual replay of one line from target/stm-opacity/ss-stm-base-64.txt"]
fn replay_wide_ss_stm_base() {
    replay::<stm_backends::model::SsStmBaseWide<Recorder>>();
}

#[cfg(feature = "version32")]
#[test]
fn exhaustive_tl2() {
    exhaustive::<stm_backends::v32::model::Tl2<Recorder>>();
}

#[cfg(feature = "version32")]
#[test]
#[ignore = "manual replay of one line from target/stm-opacity/tl2-bounded.txt"]
fn replay_tl2() {
    replay::<stm_backends::v32::model::Tl2<Recorder>>();
}

#[cfg(feature = "version32")]
#[test]
fn exhaustive_norec() {
    exhaustive::<stm_backends::v32::model::Norec<Recorder>>();
}

#[cfg(feature = "version32")]
#[test]
#[ignore = "manual replay of one line from target/stm-opacity/norec-bounded.txt"]
fn replay_norec() {
    replay::<stm_backends::v32::model::Norec<Recorder>>();
}

// Establish the initial owner and version using real, sequential requests.
// The recorded history starts after setup, with the same values and a live
// scratch for each worker. Only the two requests under test are scheduled.
#[derive(Clone, Copy, Debug)]
struct Deferred {
    case: Case,
    tick: bool,
}

const DEFERRED: &[Deferred] = &[
    Deferred {
        case: Case("equal-writer", [60, 40], [Publish(30), Publish(70)]),
        tick: false,
    },
    Deferred {
        case: Case("writer-aba", [60, 40], [Publish(30), Sum(true)]),
        tick: true,
    },
    Deferred {
        case: Case("lock-aba", [0, 100], [Inc, Inc]),
        tick: true,
    },
];

impl Scenario<2> for Deferred {
    fn name(self) -> &'static str {
        self.case.name()
    }
    fn initial(self) -> [u32; 2] {
        self.case.initial()
    }
    fn max_ops(self) -> usize {
        self.case.max_ops()
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 2]) {
        let db = ops::Stm::<B>::with_layout(ops::Layout::fixed(self.initial())).unwrap();
        let mut contexts = [Cx::new(), Cx::new()];
        let left = self.initial()[0];
        assert_eq!(Publish(left).run(&db, &mut contexts[0], 1).result, Ok(left));
        if self.tick {
            assert_eq!(
                Sum(false).run(&db, &mut contexts[1], 1),
                Report {
                    result: Err(Error::RetryLimit {
                        last: ConflictReason::Read
                    }),
                    attempts: 1,
                    conflicts: 1,
                }
            );
        }
        let contexts = contexts.map(std::sync::Mutex::new);
        let reports = drive(&|id| self.case.2[id].run(&db, &mut contexts[id].lock().unwrap(), 1));
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<2>) -> bool {
        self.case.valid(run)
    }
}

#[cfg(feature = "version32")]
#[test]
fn exhaustive_dctl() {
    exhaust::<stm_backends::v32::model::Dctl<Recorder>, _>("", CASES);
    exhaust::<stm_backends::v32::model::Dctl<Recorder>, _>("deferred-", DEFERRED);
}

#[cfg(feature = "version32")]
#[test]
#[ignore = "manual replay of one line from target/stm-opacity/{,deferred-}dctl-bounded.txt"]
fn replay_dctl() {
    replay::<stm_backends::v32::model::Dctl<Recorder>>();
}

// Worker 0 reads its own earlier version. A blind overwrite by worker 1
// can change the writer while preserving the version, even under a lock
// later acquired by worker 0. The reverse order also permits a blind write.
const OVERWRITES: &[Deferred] = &[Deferred {
    case: Case("read-own-overwritten", [0, 100], [Inc, Publish(30)]),
    tick: false,
}];

#[cfg(feature = "version32")]
#[test]
fn exhaustive_dcotl() {
    exhaust::<stm_backends::v32::model::Dcotl<Recorder>, _>("", CASES);
    exhaust::<stm_backends::v32::model::Dcotl<Recorder>, _>("deferred-", DEFERRED);
    exhaust::<stm_backends::v32::model::Dcotl<Recorder>, _>("overwrite-", OVERWRITES);
}

#[cfg(feature = "version32")]
#[test]
#[ignore = "manual replay of one line from target/stm-opacity/{,deferred-,overwrite-}dcotl-bounded.txt"]
fn replay_dcotl() {
    replay::<stm_backends::v32::model::Dcotl<Recorder>>();
}

const LOCKS: &[Case] = &[
    Case("reader-pair", [60, 40], [Sum(false), Sum(true)]),
    Case("writer-priority", [60, 40], [Publish(30), Publish(40)]),
    Case("upgrade-priority", [0, 0], [RepeatInc, Inc]),
];

#[cfg(feature = "version32")]
#[test]
fn exhaustive_2plsf() {
    exhaust::<stm_backends::v32::model::TwoPlsf<Recorder>, _>("", CASES);
    exhaust::<stm_backends::v32::model::TwoPlsf<Recorder>, _>("locks-", LOCKS);
}

#[cfg(feature = "version32")]
#[test]
#[ignore = "manual replay of one line from target/stm-opacity/{,locks-}2plsf-bounded.txt"]
fn replay_2plsf() {
    replay::<stm_backends::v32::model::TwoPlsf<Recorder>>();
}

// Worker zero has just encountered a busy sequence. Its next operation
// registers, then reads a snapshot or switches back to single-version
// execution on its first write. Setup precedes the recorded history.
#[derive(Clone, Copy, Debug)]
struct Versioned(Case);

const VERSIONED: &[Versioned] = &[
    Versioned(Case("old-pair", [60, 40], [Sum(false), Publish(30)])),
    Versioned(Case("old-abort", [60, 40], [Sum(true), Publish(30)])),
    Versioned(Case("switch-update", [0, 100], [RepeatInc, Inc])),
];

impl Scenario<2> for Versioned {
    fn name(self) -> &'static str {
        self.0.name()
    }
    fn initial(self) -> [u32; 2] {
        self.0.initial()
    }
    fn max_ops(self) -> usize {
        self.0.max_ops()
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 2]) {
        let db = ops::Stm::<B>::with_layout(ops::Layout::fixed(self.initial())).unwrap();
        let mut contexts = [Cx::new(), Cx::new()];
        prime_multiverse(&db, &mut contexts[0], self.initial()[0]);
        let contexts = contexts.map(std::sync::Mutex::new);
        let Case(_, _, programs) = self.0;
        let reports = drive(&|id| programs[id].run(&db, &mut contexts[id].lock().unwrap(), 1));
        (reports, db.into_values())
    }
    fn valid(self, run: &Run<2>) -> bool {
        self.0.valid(run)
    }
}

#[cfg(feature = "version32")]
#[test]
fn exhaustive_multiverse() {
    exhaust::<stm_backends::v32::model::Multiverse<Recorder>, _>("", CASES);
    exhaust::<stm_backends::v32::model::Multiverse<Recorder>, _>("versioned-", VERSIONED);
}

#[cfg(feature = "version32")]
#[test]
#[ignore = "manual replay of one line from target/stm-opacity/{,versioned-}multiverse-bounded.txt"]
fn replay_multiverse() {
    replay::<stm_backends::v32::model::Multiverse<Recorder>>();
}

#[test]
fn exhaustive_wide_tl2() {
    exhaustive::<stm_backends::model::Tl2Wide<Recorder>>();
}

#[test]
#[ignore = "manual replay of one line from target/stm-opacity/tl2-bounded-64.txt"]
fn replay_wide_tl2() {
    replay::<stm_backends::model::Tl2Wide<Recorder>>();
}

#[test]
fn exhaustive_wide_norec() {
    exhaustive::<stm_backends::model::NorecWide<Recorder>>();
}

#[test]
#[ignore = "manual replay of one line from target/stm-opacity/norec-bounded-64.txt"]
fn replay_wide_norec() {
    replay::<stm_backends::model::NorecWide<Recorder>>();
}

#[test]
fn exhaustive_wide_dctl() {
    exhaust::<stm_backends::model::DctlWide<Recorder>, _>("", CASES);
    exhaust::<stm_backends::model::DctlWide<Recorder>, _>("deferred-", DEFERRED);
}

#[test]
#[ignore = "manual replay of STM_REPLAY from target/stm-opacity"]
fn replay_wide_dctl() {
    replay::<stm_backends::model::DctlWide<Recorder>>();
}

#[test]
fn exhaustive_wide_dcotl() {
    exhaust::<stm_backends::model::DcotlWide<Recorder>, _>("", CASES);
    exhaust::<stm_backends::model::DcotlWide<Recorder>, _>("deferred-", DEFERRED);
    exhaust::<stm_backends::model::DcotlWide<Recorder>, _>("overwrite-", OVERWRITES);
}

#[test]
#[ignore = "manual replay of STM_REPLAY from target/stm-opacity"]
fn replay_wide_dcotl() {
    replay::<stm_backends::model::DcotlWide<Recorder>>();
}

#[test]
fn exhaustive_wide_2plsf() {
    exhaust::<stm_backends::model::TwoPlsfWide<Recorder>, _>("", CASES);
    exhaust::<stm_backends::model::TwoPlsfWide<Recorder>, _>("locks-", LOCKS);
}

#[test]
#[ignore = "manual replay of STM_REPLAY from target/stm-opacity"]
fn replay_wide_2plsf() {
    replay::<stm_backends::model::TwoPlsfWide<Recorder>>();
}

#[test]
fn exhaustive_wide_multiverse() {
    exhaust::<stm_backends::model::MultiverseWide<Recorder>, _>("", CASES);
    exhaust::<stm_backends::model::MultiverseWide<Recorder>, _>("versioned-", VERSIONED);
}

#[test]
#[ignore = "manual replay of STM_REPLAY from target/stm-opacity"]
fn replay_wide_multiverse() {
    replay::<stm_backends::model::MultiverseWide<Recorder>>();
}

#[test]
fn wide_equal_low_halves_preserve_every_prefix() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    use stm_backends::model::{DcotlWide, DctlWide, Observer};

    // Each setup allocates just two scratches, in sequence. Skip unused
    // numbers so that their actual IDs differ by exactly 2^32.
    static PEER_LOADS: AtomicU64 = AtomicU64::new(0);
    struct High;
    impl Observer for High {
        fn writer_ids_64() -> Option<&'static AtomicU64> {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            NEXT.fetch_add(u64::from(u32::MAX), SeqCst);
            Some(&NEXT)
        }

        fn writer_step(step: Step) {
            if step == Step::Load64(2) {
                PEER_LOADS.fetch_add(1, SeqCst);
            }
            Recorder::step(step);
        }

        fn step(step: Step) {
            Recorder::step(step);
        }
    }

    fn check<B: Backend>() {
        let case = Deferred {
            case: Case("abort-after-old-x", [60, 40], [Publish(30), Sum(true)]),
            tick: true,
        };
        // This serial order reaches the explicit abort. Pause after x and
        // insert a complete update, forcing rejection before returning y.
        let serial = run::<B, _>(case, "1", None);
        assert_eq!(serial.failure(case), None);
        assert_eq!(serial.reports[1].result, Err(Error::Aborted(7)));
        let first = serial
            .trace
            .iter()
            .position(|e| *e == (1, Event::ReadOut(Ok(60))))
            .unwrap();
        PEER_LOADS.store(0, SeqCst);
        let split = run::<B, _>(case, &format!("{}0", "1".repeat(first + 1)), None);
        assert_eq!(split.failure(case), None);
        assert_eq!(split.values, [30, 70]);
        assert_eq!(split.reports[0].result, Ok(30));
        assert_eq!(
            split.reports[1].result,
            Err(Error::RetryLimit {
                last: ConflictReason::Read
            })
        );
        assert!(PEER_LOADS.load(SeqCst) > 0);
        assert_eq!(
            split
                .events(1)
                .filter(|e| matches!(e, Event::ReadOut(Ok(_))))
                .count(),
            1
        );
    }
    check::<DctlWide<High>>();
    check::<DcotlWide<High>>();
}
