//! Build a new physical store for every schedule. The two scheduled
//! requests have independent contexts and no automatic retries.
use super::*;
use schedule::Mode;
use std::sync::Mutex;
use stm_host::{Cancellation, Prepared, Reservation, TrimManager};
use stm_spi::BeginError;

enum Right<'a, O: PoolOwner> {
    Reserved(Reservation<'a, O>),
    Ready(Prepared<'a, O>),
    Cancel(Cancellation<'a, O>),
}

struct Worker<B: SegmentedBackend> {
    user: Context<B>,
    growth: Manager<B>,
    trim: TrimManager<B, 32, 32>,
    inspect: B::Scratch<MAX, 0>,
}

impl<B: SegmentedBackend> Worker<B> {
    fn new<M: Driver>() -> Self {
        Self {
            user: Context::new(),
            growth: Manager::new(policy()).unwrap(),
            trim: Db::<B, M>::trim_manager(policy(), 2).unwrap(),
            inspect: B::scratch(),
        }
    }
}

fn status<B: SegmentedBackend, M: Driver>(db: &Db<B, M>) -> Option<Status> {
    match db.storage_info() {
        Ok(info) => Some(Status {
            published: info.published,
            high_water: info.high_water,
            saved: [0, 1, 2].map(|id| db.saved_generation(id, 0)),
            retiring: info.retiring_bytes,
        }),
        Err(GrowthError::InProgress) => None,
        Err(error) => panic!("{error:?}"),
    }
}

fn read_all(tx: &mut impl Attempt, scheme: Scheme, image: &mut Image) -> Result<u32, Fault> {
    let k = tx.read(scheme.base() + 4)?;
    if !(1..=2).contains(&k) {
        return Err(Fault::OutOfBounds);
    }
    for (slot, value) in image[..N + k as usize * scheme.width()]
        .iter_mut()
        .enumerate()
    {
        *value = tx.read(slot)?;
    }
    Ok(k)
}

// Quiescent probes run only before setup, between setup requests and
// after join. They are never interposed between scheduled STM attempts.
fn snapshot<B: SegmentedBackend, M: Driver>(db: &Db<B, M>) -> Image {
    let mut scratch = B::scratch::<MAX, 0>();
    let mut image = [0; MAX];
    let mut read = || {
        let mut tx = db.begin(&mut scratch).map_err(|e| match e {
            BeginError::Fault(f) => f,
            BeginError::Poisoned => panic!("poisoned store"),
        })?;
        match read_all(&mut tx, M::SCHEME, &mut image) {
            Ok(k) => tx.commit().map(|_| k),
            Err(f) => {
                tx.abort();
                Err(f)
            }
        }
    };
    let k = match read() {
        Err(Fault::Conflict(ConflictReason::Read))
            if matches!(B::ID, "dctl-bounded" | "dcotl-bounded") =>
        {
            read().unwrap()
        }
        result => result.unwrap(),
    };
    let mut tx = db.begin(&mut scratch).unwrap();
    assert_eq!(
        tx.read(N + k as usize * M::SCHEME.width()),
        Err(Fault::OutOfBounds)
    );
    tx.abort();
    image
}

// This trusted SPI reader deliberately includes management words and
// unallocated payloads, even when the request will explicitly abort.
fn inspect<B: SegmentedBackend, M: Driver>(
    db: &Db<B, M>,
    scratch: &mut B::Scratch<MAX, 0>,
    abort: bool,
) -> SegmentedReport<u32> {
    let result = match db.begin(scratch) {
        Ok(mut tx) => match read_all(&mut tx, M::SCHEME, &mut [0; MAX]) {
            Ok(_) if abort => {
                tx.abort();
                Err(Fault::Aborted(7))
            }
            Ok(k) => tx.commit().map(|_| k),
            Err(f) => {
                tx.abort();
                Err(f)
            }
        },
        Err(BeginError::Fault(f)) => Err(f),
        Err(BeginError::Poisoned) => panic!("poisoned test table"),
    };
    let r = policy().start().finish(result).break_value().unwrap();
    SegmentedReport {
        result: r.result.map_err(SegmentedError::Stm),
        attempts: r.attempts,
        conflicts: r.conflicts,
    }
}

fn setup<'a, B: SegmentedBackend, M: Driver>(
    db: &'a Db<B, M>,
    case: Case,
) -> (Option<SegmentedError>, Option<Right<'a, Db<B, M>>>) {
    let mut user = Context::new();
    let mut call = |op| {
        let report = M::call(db, &mut user, op);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        report.result
    };
    assert_eq!(call(Push(40)), Ok(40));
    assert_eq!(call(Push(60)), Ok(60));
    if case.1 == Full {
        return (None, None);
    }
    assert_eq!(call(Pop(false)), Ok(60));
    if case.1 == Readd {
        snapshot(db);
        let mut trim = Db::<B, M>::trim_manager::<32, 32>(policy(), 2).unwrap();
        let r = db.try_trim(&mut trim, Spare::None);
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        assert!(matches!(r.result, Ok(TrimOutcome::Removed { id: 1, .. })));
        snapshot(db);
    }
    if case.1 == Vacant && !case.2.contains(&Reserve) {
        return (None, None);
    }
    let shortage = call(Two).unwrap_err();
    let required = if case.1 == Readd { 1 } else { 2 };
    assert_eq!(
        shortage,
        SegmentedError::PoolExhausted {
            owner: db.owner_id(),
            required
        }
    );
    if case.1 == Vacant {
        return (Some(shortage), None);
    }
    snapshot(db);
    let mut manager = Manager::new(policy()).unwrap();
    let r = db.reserve(shortage, &mut manager);
    assert_eq!((r.attempts, r.conflicts), (1, 0));
    let prepared = r.result.unwrap().unwrap().prepare(&mut manager).unwrap();
    (None, Some(Right::Ready(prepared)))
}

fn submit<'a, B: SegmentedBackend, M: Driver>(
    db: &'a Db<B, M>,
    worker: &mut Worker<B>,
    action: Action,
    shortage: Option<SegmentedError>,
    pending: &Mutex<Option<Right<'a, Db<B, M>>>>,
) -> Report {
    let (answer, attempts, conflicts) = match action {
        Trim | TrimWriteFault | TrimCommitFault => {
            let r = db.try_trim(&mut worker.trim, Spare::None);
            (Answer::Trimmed(r.result), r.attempts, r.conflicts)
        }
        Reserve => {
            let r = db.reserve(shortage.unwrap(), &mut worker.growth);
            let result = r.result.map(|right| {
                *pending.lock().unwrap() = Some(Right::Reserved(right.unwrap()));
            });
            (Answer::Managed(result), r.attempts, r.conflicts)
        }
        Publish(_) | Cancel => {
            let mut slot = pending.lock().unwrap();
            let Some(Right::Ready(right)) = slot.take() else {
                unreachable!()
            };
            if action == Cancel {
                let r = right.cancel(&mut worker.growth);
                assert_eq!(r.cause, stm_host::CancelCause::Requested);
                let result = r.result.map_err(|f| {
                    *slot = Some(Right::Cancel(f.pending));
                    f.error
                });
                (Answer::Managed(result), r.attempts, r.conflicts)
            } else {
                let r = right.publish(&mut worker.growth);
                let result = r.result.map_err(|f| {
                    *slot = Some(Right::Ready(f.prepared));
                    f.error
                });
                (Answer::Managed(result), r.attempts, r.conflicts)
            }
        }
        _ => {
            let r = match action {
                Inspect(abort) => inspect(db, &mut worker.inspect, abort),
                _ => M::call(db, &mut worker.user, action),
            };
            let result = r.result.map_err(|e| match e {
                SegmentedError::PoolExhausted { owner, required } => {
                    assert_eq!(owner, db.owner_id());
                    SegmentedError::PoolExhausted { owner: 0, required }
                }
                _ => e,
            });
            (Answer::User(result), r.attempts, r.conflicts)
        }
    };
    Report {
        answer,
        attempts,
        conflicts,
    }
}

fn recover<B: SegmentedBackend, M: Driver>(
    db: &Db<B, M>,
    mut state: State,
    right: Option<Right<'_, Db<B, M>>>,
    workers: &mut [Worker<B>; 2],
    actions: [Action; 2],
) {
    assert_eq!(state.reserved, right.is_some());
    assert_eq!(instrument::last(), state.tags(false));
    if let Some(right) = right {
        let id = actions
            .iter()
            .position(|a| matches!(a, Reserve | Publish(_) | Cancel))
            .unwrap();
        let manager = &mut workers[id].growth;
        let r = match right {
            Right::Reserved(r) => r.cancel(manager),
            Right::Cancel(r) => r.resume(manager),
            Right::Ready(r) => {
                let r = r.publish(manager);
                assert_eq!((r.attempts, r.conflicts), (1, 0));
                r.result.unwrap();
                state.apply(Publish(false));
                assert_eq!(snapshot(db), state.published());
                assert_eq!(instrument::last(), state.tags(false));
                return reuse(db, state, workers, actions);
            }
        };
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        r.result.unwrap();
        state.apply(Cancel);
        assert_eq!(snapshot(db), state.published());
    }
    reuse(db, state, workers, actions);
}

fn reuse<B: SegmentedBackend, M: Driver>(
    db: &Db<B, M>,
    mut state: State,
    workers: &mut [Worker<B>; 2],
    actions: [Action; 2],
) {
    assert_eq!(status(db), Some(state.status(false)));
    for (worker, action) in workers.iter_mut().zip(actions) {
        if action.trim() {
            let r = db.try_trim(&mut worker.trim, Spare::KeepOne);
            let expected = state.keep_one();
            assert_eq!((r.attempts, r.conflicts, r.result), (1, 0, Ok(expected)));
        } else if !action.management() {
            let (r, expected) = if matches!(action, Inspect(_)) {
                (
                    inspect(db, &mut worker.inspect, false),
                    Answer::User(Ok(state.k as u32)),
                )
            } else {
                (M::call(db, &mut worker.user, Peek), state.apply(Peek))
            };
            assert_eq!(
                (r.attempts, r.conflicts, Answer::User(r.result)),
                (1, 0, expected)
            );
        }
    }
    assert_eq!(snapshot(db), state.published());
    assert_eq!(instrument::last(), state.tags(false));
}

pub(super) fn execute<B: SegmentedBackend, M: Driver>(
    case: Case,
    prefix: &str,
    mode: Mode<'_>,
) -> (Run, Result<State, usize>) {
    instrument::reset();
    let state = State::new::<Observed<B>, M>(case.1);
    let db = Db::<Observed<B>, M>::try_new([0; N], 2, state.budget).unwrap();
    let (shortage, right) = setup(&db, case);
    assert_eq!(
        snapshot(&db),
        state.published(),
        "{} {:?} {}",
        B::ID,
        M::SCHEME,
        case.0
    );
    assert_eq!(instrument::last(), state.tags(false));
    assert_eq!(status(&db), Some(state.status(false)));
    let pending = Mutex::new(right);
    let workers = [0, 1].map(|_| Mutex::new(Worker::new::<M>()));
    let schedule = schedule::drive(
        prefix,
        mode,
        &|id| {
            let action = case.2[id];
            let mut worker = workers[id].lock().unwrap();
            instrument::request(action, M::SCHEME, || {
                submit(&db, &mut worker, action, shortage, &pending)
            });
        },
        || status(&db),
    );
    let run = Run {
        trace: schedule.trace,
        choices: schedule.choices,
        switches: schedule.switches,
        final_image: snapshot(&db),
        final_status: status(&db).unwrap(),
    };
    let result = check::validate(case, state, &run);
    if let Ok(final_state) = result {
        if run.final_status.retiring > 0 {
            let bytes = state.bytes;
            let tags = instrument::reclaim(|| {
                assert_eq!(
                    db.try_reclaim(),
                    Ok(Some(TrimOutcome::Removed { id: 1, bytes }))
                );
            });
            let width = M::SCHEME.width();
            assert_eq!(tags, state.tags(false)[width..2 * width]);
            assert_eq!(status(&db), Some(final_state.status(false)));
        }
        assert_eq!(db.try_reclaim(), Ok(None));
        let mut workers = workers.map(|w| w.into_inner().unwrap());
        recover(
            &db,
            final_state,
            pending.into_inner().unwrap(),
            &mut workers,
            case.2,
        );
    }
    (run, result)
}

pub(super) fn interrupt_at_drop(run: &Run) -> Option<String> {
    let i = run
        .trace
        .iter()
        .position(|(id, mark)| *id == 0 && matches!(mark, Mark::Dropped(_)))?;
    let count = run.trace[..=i]
        .iter()
        .filter(|(_, m)| !matches!(m, Mark::Probe(_)))
        .count();
    Some(format!("{}1", &run.choices[..count]))
}

pub(super) fn smoke<B: SegmentedBackend, M: Driver>() {
    for &case in CASES {
        if matches!(case.0, "alloc" | "republish-alloc") {
            retry_after_switch::<Observed<B>, M>(case);
        }
        for prefix in ["", "1", "001", "110"] {
            let (run, result) = execute::<B, M>(case, prefix, Mode::Sample);
            assert!(
                result.is_ok(),
                "{} {:?} {} {prefix} {result:?} {run:?}",
                B::ID,
                M::SCHEME,
                case.0
            );
            if prefix.is_empty()
                && let Some(cut) = interrupt_at_drop(&run)
            {
                if case.0 == "read" {
                    use_during_release::<Observed<B>, M>(case, &cut);
                }
                let (run, result) = execute::<B, M>(case, &cut, Mode::Sample);
                assert!(
                    result.is_ok(),
                    "{} {:?} {} {cut} {result:?} {run:?}",
                    B::ID,
                    M::SCHEME,
                    case.0
                );
            }
        }
    }
}

// Exercise a real generated retry outside the single-attempt exploration.
// Worker 1 has the old table but has not yet entered the backend. The
// manager must finish before we let it perform even its first STM read.
fn retry_after_switch<B: SegmentedBackend, M: Driver>(case: Case) {
    use Event::*;
    use Mark::*;
    instrument::reset();
    let mut state = State::new::<B, M>(case.1);
    let db = Db::<B, M>::try_new([0; N], 2, state.budget).unwrap();
    let (_, right) = setup(&db, case);
    let pending = Mutex::new(right);
    let old = state.tags(false);
    let [change, user] = case.2;
    assert_eq!(snapshot(&db), state.published());
    let shortage = if change == Trim {
        let err = M::call(&db, &mut Context::new(), Two).result.unwrap_err();
        assert_eq!(
            err,
            SegmentedError::PoolExhausted {
                owner: db.owner_id(),
                required: 2
            }
        );
        Some(err)
    } else {
        None
    };
    let mut managed = state.apply(change);
    let bytes = state.bytes;
    if change == Trim {
        managed = Answer::Trimmed(Ok(TrimOutcome::Retired { id: 1, bytes }));
    }
    let new = state.tags(false);
    let status_after = state.status(change == Trim);
    let schedule = schedule::drive(
        "110",
        Mode::Sample,
        &|id| {
            instrument::request(case.2[id], M::SCHEME, || {
                if id == 0 {
                    let mut worker = Worker::new::<M>();
                    let r = submit(&db, &mut worker, change, None, &pending);
                    assert_eq!(r, managed.report());
                    assert_eq!(status(&db), Some(status_after));
                    if let Some(shortage) = shortage {
                        assert_eq!(db.try_reclaim(), Err(GrowthError::InProgress));
                        let r = db.reserve(shortage, &mut worker.growth);
                        assert_eq!(
                            (r.result.unwrap_err(), r.attempts, r.conflicts),
                            (GrowthError::InProgress, 1, 0)
                        );
                        assert_eq!(status(&db), Some(status_after));
                    }
                    return r;
                }
                let r = M::call_with(
                    &db,
                    &mut Context::new(),
                    user,
                    Policy::max_attempts(2).unwrap(),
                );
                Report {
                    answer: Answer::User(r.result),
                    attempts: r.attempts,
                    conflicts: r.conflicts,
                }
            });
        },
        || status(&db),
    );
    let mut calls = schedule
        .trace
        .iter()
        .filter_map(|&(id, mark)| match (id, mark) {
            (1, Spi(Atomic(_)) | Probe(_)) => None,
            (1, mark) => Some(mark),
            _ => None,
        });
    let generation = M::SCHEME.base() + 13;
    let stale = if state.deferred {
        Err(Fault::Conflict(ConflictReason::Read))
    } else {
        Ok(state.table_generation)
    };
    for expected in [
        Invoke,
        Acquired(old),
        Spi(Began(Ok(()))),
        Spi(Read(generation)),
        Spi(ReadOut(stale)),
        Spi(Abort),
        Spi(Aborted),
        Acquired(new),
        Spi(Began(Ok(()))),
        Spi(Read(generation)),
        Spi(ReadOut(Ok(state.table_generation))),
    ] {
        assert_eq!(
            calls.next(),
            Some(expected),
            "{} {:?} {}",
            B::ID,
            M::SCHEME,
            case.0
        );
    }
    let mut answer = state.apply(user);
    if let Answer::User(Err(SegmentedError::PoolExhausted { owner, .. })) = &mut answer {
        *owner = db.owner_id();
    }
    assert_eq!(
        calls.next_back(),
        Some(Returned(Report {
            answer,
            attempts: 2,
            conflicts: 1
        }))
    );
    assert_eq!(status(&db), Some(status_after));
    assert_eq!(snapshot(&db), state.published());
    let dropped = instrument::reclaim(|| {
        let expected = (change == Trim).then_some(TrimOutcome::Removed { id: 1, bytes });
        assert_eq!(db.try_reclaim(), Ok(expected));
        assert_eq!(db.try_reclaim(), Ok(None));
    });
    let width = M::SCHEME.width();
    if change == Trim {
        assert_eq!(dropped, old[width..2 * width]);
    } else {
        assert!(dropped.is_empty());
    }
    assert_eq!(status(&db), Some(state.status(false)));
}

// A separate directed check can submit a fresh request on DCTL's next
// tick. Do not insert that request into the one-attempt exploration.
fn use_during_release<B: SegmentedBackend, M: Driver>(case: Case, cut: &str) {
    instrument::reset();
    let mut state = State::new::<B, M>(Vacant);
    let db = Db::<B, M>::try_new([0; N], 2, state.budget).unwrap();
    assert!(matches!(setup(&db, case), (None, None)));
    assert_eq!(snapshot(&db), state.published());
    let expected = state.apply(Trim).report();
    let growth = Mutex::new(None);
    let schedule = schedule::drive(
        cut,
        Mode::Sample,
        &|id| {
            let mut worker = Worker::new::<M>();
            if id == 0 {
                instrument::request(Trim, M::SCHEME, || {
                    submit(&db, &mut worker, Trim, None, &growth)
                });
                return;
            }
            schedule::emit(Mark::Invoke);
            assert_eq!(status(&db), Some(state.status(true)));
            if state.deferred {
                let r = inspect(&db, &mut worker.inspect, false);
                assert_eq!(
                    (r.attempts, r.conflicts, Answer::User(r.result)),
                    (1, 1, Answer::conflict(Inspect(false), ConflictReason::Read))
                );
            }
            let r = inspect(&db, &mut worker.inspect, false);
            assert_eq!((r.attempts, r.conflicts, r.result), (1, 0, Ok(1)));
            let updated = submit(&db, &mut worker, Bump, None, &growth);
            assert_eq!(updated, Answer::User(Ok(41)).report());
            assert_eq!(status(&db), Some(state.status(true)));
            schedule::emit(Mark::Returned(updated));
        },
        || status(&db),
    );
    assert!(schedule.trace.contains(&(0, Mark::Returned(expected))));
    state.apply(Bump);
    assert_eq!(status(&db), Some(state.status(false)));
    assert_eq!(snapshot(&db), state.published());
}

// Exercise parking and maintenance outside the single-attempt exploration.
mod parking {
    use super::*;
    use std::{cell::Cell, sync::mpsc, time::Duration};
    use stm_spi::SegmentedRebase;

    type Pause = (mpsc::Sender<()>, mpsc::Receiver<()>);
    thread_local! {
        static PAUSE: Cell<Option<Pause>> = const { Cell::new(None) };
    }

    struct Stop;
    impl stm_backends::model::Observer for Stop {
        fn step(step: Step) {
            if matches!(step, Step::Candidate(..))
                && let Some((signal, resume)) = PAUSE.take()
            {
                let _ = signal.send(());
                let _ = resume.recv();
            }
        }
    }

    fn park<B: SegmentedRebase, M: Driver>() {
        let case = Case("park", Readd, [Trim, Publish(false)]);
        let mut state = State::new::<B, M>(Readd);
        let mut db = Db::<B, M>::try_new([0; N], 2, state.budget).unwrap();
        let address = db.segment_address(0).unwrap();
        {
            let (_, Some(Right::Ready(ready))) = setup(&db, case) else {
                unreachable!()
            };
            assert_eq!(snapshot(&db), state.published());
            let mut trim = Db::<B, M>::trim_manager::<32, 32>(policy(), 2).unwrap();
            let db = &db;
            std::thread::scope(|scope| {
                let (signal, paused) = mpsc::channel();
                let (go, resume) = mpsc::channel();
                let worker = scope.spawn(move || {
                    PAUSE.set(Some((signal, resume)));
                    db.try_trim(&mut trim, Spare::None)
                });
                paused.recv_timeout(Duration::from_secs(10)).unwrap();
                assert_eq!(db.storage_info(), Err(GrowthError::InProgress));
                ready.park().unwrap();
                go.send(()).unwrap();
                let r = worker.join().unwrap();
                assert_eq!(
                    (r.attempts, r.conflicts, r.result),
                    (1, 0, Err(GrowthError::InProgress))
                );
            });
        }
        assert_eq!(status(&db), Some(state.status(false)));
        db.rebase().unwrap();
        let Some(stm_host::Resumed::Prepared(ready)) = db.resume_growth().unwrap() else {
            unreachable!()
        };
        let r = ready.publish(&mut Manager::new(policy()).unwrap());
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        r.result.unwrap();
        state.apply(Publish(false));
        assert_eq!(snapshot(&db), state.published());
        let r = M::call(&db, &mut Context::new(), Push(80));
        assert_eq!(
            (r.attempts, r.conflicts, Answer::User(r.result)),
            (1, 0, state.apply(Push(80)))
        );
        assert_eq!(snapshot(&db), state.published());
        assert_eq!(status(&db), Some(state.status(false)));
        assert_eq!(db.segment_address(0), Some(address));
    }

    // Hold a registration for K=1 without any backend locks. Once K=2
    // has been installed and a fresh replacement is parked, looking at
    // the current prefix alone would incorrectly allow maintenance.
    fn forgotten<B: SegmentedRebase, M: Driver>() {
        use stm::RebaseError::Locked;
        instrument::reset();
        let case = Case("forgotten", Readd, [Publish(false), Peek]);
        let mut state = State::new::<B, M>(case.1);
        let mut db = Db::<B, M>::try_new([0; N], 2, state.budget).unwrap();
        let (_, Some(Right::Ready(ready))) = setup(&db, case) else {
            unreachable!()
        };
        assert_eq!(snapshot(&db), state.published());
        instrument::forget_next_view();
        assert_eq!(
            db.begin(&mut B::scratch::<1, 0>()).err(),
            Some(BeginError::Fault(Fault::Conflict(ConflictReason::Begin)))
        );
        let mut manager = Manager::new(policy()).unwrap();
        ready.publish(&mut manager).result.unwrap();
        state.apply(Publish(false));
        assert_eq!(snapshot(&db), state.published());
        let shortage = M::call(&db, &mut Context::new(), Two).result.unwrap_err();
        db.reserve(shortage, &mut manager)
            .result
            .unwrap()
            .unwrap()
            .prepare(&mut manager)
            .unwrap()
            .park()
            .unwrap();
        state.apply(Reserve);
        assert_eq!(snapshot(&db), state.published());
        assert_eq!(db.rebase(), Err(Locked));
        assert_eq!(db.resume_growth().err(), Some(Locked));
        assert_eq!(snapshot(&db), state.published());
        assert_eq!(status(&db), Some(state.status(false)));
    }

    // A normal pin ends on abort. Its retirement charge still remains
    // until the manager explicitly reclaims the unreachable allocation.
    fn deferred<B: SegmentedRebase, M: Driver>() {
        use stm::RebaseError::Mismatch;
        instrument::reset();
        let case = Case("deferred", Vacant, [Trim, Inspect(false)]);
        let mut state = State::new::<B, M>(case.1);
        let mut db = Db::<B, M>::try_new([0; N], 2, state.budget).unwrap();
        assert!(matches!(setup(&db, case), (None, None)));
        let old = state.tags(false);
        assert_eq!(snapshot(&db), state.published());
        let schedule = schedule::drive(
            "110",
            Mode::Sample,
            &|id| {
                let action = case.2[id];
                instrument::request(action, M::SCHEME, || {
                    submit(
                        &db,
                        &mut Worker::new::<M>(),
                        action,
                        None,
                        &Mutex::new(None),
                    )
                });
            },
            || status(&db),
        );
        state.apply(Trim);
        let bytes = state.bytes;
        let retired = Answer::Trimmed(Ok(TrimOutcome::Retired { id: 1, bytes }));
        assert!(
            schedule
                .trace
                .contains(&(0, Mark::Returned(retired.report())))
        );
        assert_eq!(status(&db), Some(state.status(true)));
        assert_eq!(snapshot(&db), state.published());
        assert_eq!(db.rebase(), Err(Mismatch));
        assert_eq!(db.resume_growth().err(), Some(Mismatch));
        assert_eq!(status(&db), Some(state.status(true)));
        assert_eq!(snapshot(&db), state.published());
        let tags = instrument::reclaim(|| {
            assert_eq!(
                db.try_reclaim(),
                Ok(Some(TrimOutcome::Removed { id: 1, bytes }))
            );
        });
        assert_eq!(tags, old[M::SCHEME.width()..2 * M::SCHEME.width()]);
        db.rebase().unwrap();
        assert!(db.resume_growth().unwrap().is_none());
        assert_eq!(status(&db), Some(state.status(false)));
        assert_eq!(snapshot(&db), state.published());
        assert_eq!(M::call(&db, &mut Context::new(), Bump).result, Ok(41));
        state.apply(Bump);
        assert_eq!(snapshot(&db), state.published());
    }

    fn maintenance<B: SegmentedRebase, M: Driver>() {
        park::<B, M>();
        forgotten::<Observed<B>, M>();
        deferred::<Observed<B>, M>();
    }

    fn policies<B: SegmentedRebase>() {
        maintenance::<B, stm::FreeList>();
        maintenance::<B, stm::WorkerFreeList<2>>();
        maintenance::<B, stm::Indexed>();
        maintenance::<B, stm::Bitmap>();
        maintenance::<B, stm::HierarchicalBitmap>();
    }

    #[test]
    fn park_a_prepared_replacement_inside_a_trim_attempt() {
        policies::<Tl2<Stop>>();
        policies::<Norec<Stop>>();
        policies::<Dctl<Stop>>();
        policies::<Dcotl<Stop>>();
        policies::<TwoPlsf<Stop>>();
        policies::<Multiverse<Stop>>();
    }
}
