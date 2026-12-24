//! Finite SeqCst histories on real physical segments. Setup and recovery
//! surround the two one-attempt requests, never their scheduled events.
use super::{LIMIT, Schedule, drive_bounded};
use crate::{
    history::{self, Event},
    observe::{Observed, Recorder},
};
use std::{
    fs,
    io::{BufWriter, Write},
    path::Path,
    sync::Mutex,
};
use stm::{ConflictReason, Error, Fault, Policy, PoolOwner, SegmentedError};
use stm_backends::model::{Dcotl, Dctl, Global, Multiverse, Norec, SsStm, Step, Tl2, TwoPlsf};
use stm_host::{GrowthError, Manager};
use stm_spi::SegmentedBackend;
#[path = "segmented/check.rs"]
mod check;
#[path = "segmented/instrument.rs"]
mod instrument;
#[path = "../seglist/model.rs"]
mod model;
#[path = "segmented/pool_eval.rs"]
mod pool_eval;
#[path = "segmented/rebase.rs"]
mod rebase;
#[path = "../seglist/run.rs"]
mod run;
#[path = "segmented/shared.rs"]
mod shared;
use model::*;
use run::{call, deferred_clock, snapshot};

#[derive(Debug, Clone, Copy)]
enum Action {
    User(Op),
    Publish(bool),
    Inspect,
}
use Action::*;
#[derive(Debug, Clone, Copy)]
enum Setup {
    Pending,
    Full,
    One,
    Empty,
}
use Setup::*;
#[derive(Debug, Clone, Copy)]
struct Case(&'static str, Setup, [Action; 2]);

fn cases() -> [Case; 13] {
    let update = |cancel| User(Op::Replace(record(30), record(70), cancel));
    let push = User(Op::Push(record(60)));
    [
        Case("pair", Full, [update(false), User(Op::Sum(false))]),
        Case("abort-reader", Full, [update(false), User(Op::Sum(true))]),
        Case("abort-writer", Full, [update(true), User(Op::Sum(false))]),
        Case(
            "writers",
            Full,
            [
                update(false),
                User(Op::Replace(record(80), record(20), false)),
            ],
        ),
        Case("pop-pop", Full, [User(Op::Pop), User(Op::Pop)]),
        Case("push-push", One, [push, User(Op::Push(record(70)))]),
        Case("sum-pop", Full, [User(Op::Sum(false)), User(Op::Pop)]),
        Case("empty", Empty, [push, User(Op::Pop)]),
        Case("inspect", Pending, [Publish(false), Inspect]),
        Case("inspect-rollback", Pending, [Publish(true), Inspect]),
        Case("pending-reuse", Pending, [User(Op::Pop), push]),
        Case("publish", Pending, [Publish(false), push]),
        Case("rollback", Pending, [Publish(true), push]),
    ]
}

#[derive(Debug, PartialEq, Eq)]
struct ResultRow {
    result: Result<Value, SegmentedError>,
    attempts: u32,
    conflicts: u32,
}

#[derive(Debug, PartialEq, Eq)]
struct Run {
    schedule: Schedule,
    initial: Image,
    final_store: Image,
    results: [ResultRow; 2],
    failure: Option<usize>,
}

// A trusted read-only SPI probe observes K and every cell in the new
// segment, including value words that alloc would overwrite before use.
fn inspect<B: SegmentedBackend>(db: &Db<B>, scratch: &mut B::Scratch<6, 0>) -> ResultRow {
    use stm_spi::{Attempt, BeginError, SegmentedStore};
    let outcome = match db.begin(scratch) {
        Ok(mut tx) => {
            let result = tx.read(4).and_then(|k| {
                if k == 2 {
                    for slot in 18..22 {
                        tx.read(slot)?;
                    }
                }
                Ok(Value::Word(k))
            });
            match result {
                Ok(v) => tx.commit().map(|_| v),
                Err(f) => {
                    tx.abort();
                    Err(f)
                }
            }
        }
        Err(BeginError::Fault(f)) => Err(f),
        Err(BeginError::Poisoned) => panic!("poisoned test table"),
    };
    let r = Policy::max_attempts(1)
        .unwrap()
        .start()
        .finish(outcome)
        .break_value()
        .unwrap();
    ResultRow {
        result: r.result.map_err(SegmentedError::Stm),
        attempts: r.attempts,
        conflicts: r.conflicts,
    }
}

type Right<'a, B> = Option<stm_host::Prepared<'a, Db<B>>>;

fn setup<'a, B: SegmentedBackend>(
    case: Case,
    db: &'a Db<B>,
    state: &mut State,
    manager: &mut Manager<B>,
) -> Right<'a, B> {
    let mut setup = Context::new();
    let policy = Policy::max_attempts(1).unwrap();
    let first = Op::Push(record(40));
    assert_eq!(
        call(db, &mut setup, first, policy).result,
        state.apply(first, db.owner_id())
    );
    let next = Op::Push(record(60));
    let shortage = call(db, &mut setup, next, policy).result.unwrap_err();
    assert_eq!(Err(shortage), state.apply(next, db.owner_id()));
    if deferred_clock::<B>() {
        assert_eq!(snapshot(db), state.image());
    }
    let ready = db
        .reserve(shortage, manager)
        .result
        .unwrap()
        .unwrap()
        .prepare(manager)
        .unwrap();
    state.reserve();
    if matches!(case.1, Pending) {
        Some(ready)
    } else {
        ready.publish(manager).result.unwrap();
        state.publish();
        let action = match case.1 {
            Full => Some(next),
            Empty => Some(Op::Pop),
            One => None,
            Pending => unreachable!(),
        };
        if let Some(op) = action {
            if deferred_clock::<B>() {
                assert_eq!(snapshot(db), state.image());
            }
            assert_eq!(
                call(db, &mut setup, op, policy).result,
                state.apply(op, db.owner_id())
            );
        }
        None
    }
}

struct Workers<B: SegmentedBackend> {
    contexts: [Mutex<Context<B>>; 2],
    management: Mutex<Manager<B>>,
}

impl<B: SegmentedBackend> Workers<B> {
    fn new() -> Self {
        Self {
            contexts: [0, 1].map(|_| Mutex::new(Context::new())),
            management: Mutex::new(Manager::new(Policy::max_attempts(1).unwrap()).unwrap()),
        }
    }
}

fn phase<'a, B: SegmentedBackend>(
    db: &'a Db<B>,
    workers: &Workers<B>,
    pending: Right<'a, B>,
    case: Case,
    limit: usize,
    prefix: &str,
    branches: Option<&mut Vec<String>>,
) -> (Run, Right<'a, B>) {
    let Workers {
        contexts,
        management,
    } = workers;
    let policy = Policy::max_attempts(1).unwrap();
    let initial = snapshot(db);
    let pending = Mutex::new(pending);
    let (schedule, results) = drive_bounded(limit, prefix, branches, &|id| {
        let action = case.2[id];
        instrument::request(matches!(action, Publish(true)), || match action {
            User(op) => {
                let r = call(db, &mut contexts[id].lock().unwrap(), op, policy);
                let result = r.result.map_err(|e| match e {
                    SegmentedError::PoolExhausted { owner, required } => {
                        assert_eq!(owner, db.owner_id());
                        SegmentedError::PoolExhausted { owner: 0, required }
                    }
                    _ => e,
                });
                ResultRow {
                    result,
                    attempts: r.attempts,
                    conflicts: r.conflicts,
                }
            }
            Inspect => inspect(db, &mut B::scratch()),
            Publish(_) => {
                let mut slot = pending.lock().unwrap();
                let r = slot
                    .take()
                    .unwrap()
                    .publish(&mut management.lock().unwrap());
                let result = r.result.map(|_| Value::Word(0)).map_err(|failure| {
                    *slot = Some(failure.prepared);
                    let GrowthError::Stm(error) = failure.error else {
                        panic!("unexpected {:?}", failure.error)
                    };
                    SegmentedError::Stm(error)
                });
                ResultRow {
                    result,
                    attempts: r.attempts,
                    conflicts: r.conflicts,
                }
            }
        })
    });
    let outcome = Run {
        schedule,
        initial,
        final_store: snapshot(db),
        results,
        failure: None,
    };
    (outcome, pending.into_inner().unwrap())
}

fn run<B: SegmentedBackend>(case: Case, prefix: &str, branches: Option<&mut Vec<String>>) -> Run {
    let mut state = State::new::<Observed<B>>();
    let db = Db::<Observed<B>>::try_new([0; 14], 1, state.budget).unwrap();
    let policy = Policy::max_attempts(1).unwrap();
    let mut workers = Workers::new();
    let right = setup(case, &db, &mut state, workers.management.get_mut().unwrap());
    let (mut outcome, right) = phase(&db, &workers, right, case, LIMIT, prefix, branches);
    assert_eq!(outcome.initial, state.image());
    let Workers {
        contexts,
        management,
    } = workers;
    let mut manager = management.into_inner().unwrap();
    let mut state = match check::validate(case, &state, &outcome) {
        Ok(state) => state,
        Err(n) => {
            outcome.failure = Some(n);
            return outcome;
        }
    };
    // Reuse the same worker contexts and the actual publishing scratch.
    for cx in contexts {
        let op = Op::Sum(false);
        let r = call(&db, &mut cx.into_inner().unwrap(), op, policy);
        assert_eq!(
            (r.result, r.attempts, r.conflicts),
            (state.apply(op, db.owner_id()), 1, 0)
        );
        assert_eq!(snapshot(&db), state.image());
    }
    assert_eq!(right.is_some(), state.reserved);
    if let Some(ready) = right {
        let r = ready.publish(&mut manager);
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        r.result.unwrap();
        state.publish();
        let recovered = snapshot(&db);
        assert_eq!(recovered, state.image());
        assert!(covers(&recovered));
    }

    outcome
}

fn count_inspect(observed: &mut [usize; 2], result: &ResultRow) {
    if let Ok(Value::Word(k @ 1..=2)) = result.result {
        observed[k as usize - 1] += 1;
    }
}

// After successful publication a different worker at the same tick
// cannot read the generation yet. An unrelated read conflict is not evidence of this.
fn inspect_conflict(run: &Run) -> usize {
    let conflict = Err(SegmentedError::Stm(Error::RetryLimit {
        last: ConflictReason::Read,
    }));
    if run.results[1].result != conflict {
        return 0;
    }
    if run.results[0].result.is_err() {
        return 0;
    }
    let trace = &run.schedule.trace;
    let release = trace
        .iter()
        .position(|e| *e == (0, Event::TableReleased(true)))
        .unwrap();
    let start = trace
        .iter()
        .position(|e| *e == (1, Event::TableAcquired))
        .unwrap();
    // Overlapping inspectors can also lose a backend read while the
    // publishing writer holds the STM metadata. Count only later starts.
    if release >= start {
        return 0;
    }
    assert!(
        trace
            .iter()
            .filter(|(id, _)| *id == 1)
            .filter_map(|(_, e)| {
                if let Event::Read(slot) = e {
                    Some(*slot)
                } else {
                    None
                }
            })
            .eq([13])
    );
    1
}

fn inspect_coverage<B: SegmentedBackend>(observed: [usize; 2], conflicts: usize, rollback: bool) {
    assert!(observed[0] > 0);
    assert_eq!(observed[1] > 0, !rollback && !deferred_clock::<B>());
    assert_eq!(conflicts > 0, !rollback && deferred_clock::<B>());
}

fn exhaust<B: SegmentedBackend>() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/stm-segmented-opacity");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{}.txt", B::ID));
    let mut log = BufWriter::new(fs::File::create(&file).unwrap());
    writeln!(log,"# {} SeqCst workers=2 slots=22 attempts=1 retries=0 max_preemptions={LIMIT} forced_switches_excluded=true",B::ID).unwrap();
    let mut total = 0;
    let mut shortest = None;
    for case in cases() {
        let mut queue = vec![String::new()];
        let mut counts = [0; LIMIT + 1];
        let mut prefixes = 0;
        let mut max = [0; 2];
        let mut wins = [0; 2];
        let mut conflicts = [0; 2];
        let mut late_conflicts = [0; 2];
        let mut observed = [0; 2];
        let mut read_conflicts = 0;
        while let Some(prefix) = queue.pop() {
            let r = run::<B>(case, &prefix, Some(&mut queue));
            if prefixes == 0 {
                writeln!(log, "# {case:?} initial={:?}", r.initial).unwrap();
            }
            let choices = &r.schedule.choices;
            let trace = &r.schedule.trace;
            prefixes += trace.len();
            writeln!(log, "{} {choices}", case.0).unwrap();
            if let Some(n) = r.failure
                && shortest.is_none_or(|old| n < old)
            {
                shortest = Some(n);
                let events = &trace[..trace.len().min(n)];
                fs::write(file.with_extension("failure.txt"),format!("{} {choices}\nprefix={n} initial={:?} final={:?} reports={:?}\n{events:#?}",case.0,r.initial,r.final_store,r.results)).unwrap();
            }
            for id in 0..2 {
                let count = trace
                    .iter()
                    .filter(|(worker, e)| {
                        *worker == id && matches!(e, Event::Read(_) | Event::Write(..))
                    })
                    .count();
                max[id] = max[id].max(count);
                wins[id] += usize::from(r.results[id].result.is_ok());
                conflicts[id] += r.results[id].conflicts as usize;
                if r.results[id].conflicts != 0 && trace.contains(&(id, Event::Wrote(Ok(())))) {
                    late_conflicts[id] += 1;
                }
                if matches!(case.2[id], Inspect) {
                    count_inspect(&mut observed, &r.results[id]);
                    read_conflicts += inspect_conflict(&r);
                }
            }
            let count = &mut counts[r.schedule.switches];
            if *count == 0 {
                assert_eq!(run::<B>(case, choices, None), r)
            }
            *count += 1;
        }
        assert!(counts.iter().all(|&n| n != 0));
        if case.0 == "writers" && B::ID != <Global<Recorder> as stm::Backend>::ID {
            assert!(late_conflicts.iter().all(|&n| n > 0));
        }
        if let [Publish(rollback), Inspect] = case.2 {
            inspect_coverage::<B>(observed, read_conflicts, rollback);
        }
        let completed = counts.iter().sum::<usize>();
        total += completed;
        write!(log,"# {} completed={completed} by_preemptions={counts:?} prefixes={prefixes} max_ops={max:?} commits={wins:?} conflicts={conflicts:?} after_write={late_conflicts:?} inspect_k={observed:?}",case.0).unwrap();
        if deferred_clock::<B>() {
            write!(log, " inspect_read_conflicts={read_conflicts}").unwrap();
        }
        writeln!(log).unwrap();
        log.flush().unwrap();
    }
    writeln!(
        log,
        "# completed={total} cutoff=0 shortest_failure={shortest:?}"
    )
    .unwrap();
    log.flush().unwrap();
    assert_eq!(shortest, None, "see {}", file.display());
}

fn replay<B: SegmentedBackend>() {
    let selection = std::env::var("STM_REPLAY").unwrap();
    let (name, choices) = selection.trim().split_once(' ').unwrap();
    let case = cases().into_iter().find(|case| case.0 == name).unwrap();
    let r = run::<B>(case, choices, None);
    eprintln!("{r:#?}");
    assert_eq!(r.schedule.choices, choices);
    assert_eq!(r.failure, None);
}

#[cfg(feature = "version32")]
use stm_backends::v32::model::{
    Dcotl as DcotlNarrow, Dctl as DctlNarrow, Multiverse as MultiverseNarrow, Norec as NorecNarrow,
    SsStm as SsStmNarrow, Tl2 as Tl2Narrow, TwoPlsf as TwoPlsfNarrow,
};

macro_rules! suite {
    ($b:ident,$test:ident,$replay:ident) => {
        #[test]
        fn $test() {
            exhaust::<$b<Recorder>>()
        }
        #[test]
        #[ignore = "manual replay of STM_REPLAY from target/stm-segmented-opacity"]
        fn $replay() {
            replay::<$b<Recorder>>()
        }
    };
}
suite!(Global, exhaustive_segmented_global, replay_segmented_global);
#[cfg(feature = "version32")]
suite!(
    SsStmNarrow,
    exhaustive_segmented_ss_stm,
    replay_segmented_ss_stm
);
suite!(
    SsStm,
    exhaustive_segmented_ss_stm_wide,
    replay_segmented_ss_stm_wide
);
#[cfg(feature = "version32")]
suite!(Tl2Narrow, exhaustive_segmented_tl2, replay_segmented_tl2);
#[cfg(feature = "version32")]
suite!(
    NorecNarrow,
    exhaustive_segmented_norec,
    replay_segmented_norec
);
#[cfg(feature = "version32")]
suite!(DctlNarrow, exhaustive_segmented_dctl, replay_segmented_dctl);
#[cfg(feature = "version32")]
suite!(
    DcotlNarrow,
    exhaustive_segmented_dcotl,
    replay_segmented_dcotl
);
#[cfg(feature = "version32")]
suite!(
    TwoPlsfNarrow,
    exhaustive_segmented_2plsf,
    replay_segmented_2plsf
);
#[cfg(feature = "version32")]
suite!(
    MultiverseNarrow,
    exhaustive_segmented_multiverse,
    replay_segmented_multiverse
);
suite!(
    Tl2,
    exhaustive_segmented_tl2_wide,
    replay_segmented_tl2_wide
);
suite!(
    Norec,
    exhaustive_segmented_norec_wide,
    replay_segmented_norec_wide
);
suite!(
    Dctl,
    exhaustive_segmented_dctl_wide,
    replay_segmented_dctl_wide
);
suite!(
    Dcotl,
    exhaustive_segmented_dcotl_wide,
    replay_segmented_dcotl_wide
);
suite!(
    TwoPlsf,
    exhaustive_segmented_2plsf_wide,
    replay_segmented_2plsf_wide
);
suite!(
    Multiverse,
    exhaustive_segmented_multiverse_wide,
    replay_segmented_multiverse_wide
);
