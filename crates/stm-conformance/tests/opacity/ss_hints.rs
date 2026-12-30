//! Deterministic races through the generated SS-STM hint paths.
use super::{
    Backend, ConflictReason, Cx, Error, Event, Gate, Inc, Observed, Policy, Recorder, Step, Sum,
    history,
    observe::{
        Hint::{self, *},
        capture, dispatch,
    },
    ops, thread,
};
use stm::{Fault, containers::Failure};
use stm_backends::model::SsStm;

#[cfg(feature = "version-groups")]
struct Siblings;
#[cfg(feature = "version-groups")]
impl stm_spi::VersionGroups for Siblings {
    // Slot zero uses a different physical head. Slot 64 is independent.
    const FIXED: &'static [(usize, usize)] = &[(0, 1)];
}
#[cfg(feature = "version-groups")]
type Grouped =
    <stm_backends::GroupedSsStm<Siblings> as stm_backends::model::FixedFixture>::Instrumented<
        Recorder,
    >;

#[path = "reread.rs"]
mod reread;

stm::stm_module! {
    pub mod paired {
        pub shared { values: [u32; 65] }

        pub transaction get(src: u32) -> u32 {
            read(values[src])
        }

        pub transaction add(src: u32, dst: u32, delta: u32) -> u32 {
            let next = read(values[src]) + delta;
            write(values[dst], next);
            next
        }
    }
}

fn failed_cas<B: Backend>() -> Event {
    Event::Atomic(if B::ID.ends_with("-64") {
        Step::Cas64(Err(2))
    } else {
        Step::Cas(Err(2))
    })
}

fn unlock<B: Backend>(version: u32) -> Event {
    Event::Atomic(if B::ID.ends_with("-64") {
        Step::Store64(version.into())
    } else {
        Step::Store(version)
    })
}

pub(super) struct Race {
    before: Vec<Event>,
    winner: Vec<Event>,
    after: Vec<Event>,
    retry: Vec<Event>,
    pub(super) hints: Vec<Hint>,
}

impl Race {
    // The history checker takes two attempts. Pair the winner with each
    // attempt in turn, preserving the real-time order of the retry.
    pub(super) fn check<const N: usize>(
        &self,
        initial: [u32; N],
        won: [u32; N],
        final_values: [u32; N],
    ) {
        let mut trace = Vec::new();
        trace.extend(self.before.iter().map(|&e| (0, e)));
        trace.extend(self.winner.iter().map(|&e| (1, e)));
        trace.extend(self.after.iter().map(|&e| (0, e)));
        assert_eq!(
            history::failure(initial, &trace, Some(won)),
            None,
            "{trace:?}"
        );
        if self.retry.is_empty() {
            assert_eq!(won, final_values);
        } else {
            trace.retain(|&(id, _)| id == 1);
            trace.extend(self.retry.iter().map(|&e| (0, e)));
            assert_eq!(
                history::failure(initial, &trace, Some(final_values)),
                None,
                "{trace:?}"
            );
        }
    }
}

pub(super) fn race<T: Send>(
    stop: Event,
    limit: u32,
    run: impl FnOnce() -> T + Send,
    winner: impl FnOnce(),
) -> (T, Race) {
    thread::scope(|scope| {
        let (gate, port) = Gate::new();
        let worker = scope.spawn(|| dispatch(|| port.run(run)));
        let mut before = Vec::new();
        loop {
            let event = gate.next();
            before.push(event);
            assert!(!event.terminal(), "missed {stop:?}: {before:?}");
            if event == stop {
                break;
            }
        }
        let ((), winner) = capture(winner);
        let mut after = Vec::new();
        loop {
            let event = gate.next();
            after.push(event);
            if event.terminal() {
                break;
            }
        }
        let mut retry = Vec::new();
        if limit == 2 {
            gate.expect_retry();
            retry.push(Event::Begin);
            retry.extend(gate.batch(usize::MAX));
        }
        drop(gate);
        let (report, hints) = worker.join().unwrap();
        (
            report,
            Race {
                before,
                winner,
                after,
                retry,
                hints,
            },
        )
    })
}

fn stale_pair<B: Backend>(dst: u32, limit: u32) {
    use paired::{Context, Initial, Stm, add};

    // Slot 64 and slot 0 collide in the bitmap. Only an exact match may
    // link the destination to the source version at write time.
    let mut initial = [90; 65];
    initial[0] = 10;
    let db = Stm::<Observed<B>>::with_initial(Initial { values: initial }).unwrap();
    let mut cx = Context::<Observed<B>>::new();
    let once = Policy::max_attempts(1).unwrap();
    let (report, race) = race(
        Event::Commit,
        limit,
        || {
            add::bind(&db, 0, dst, 1)
                .unwrap()
                .run(&mut cx, Policy::max_attempts(limit).unwrap())
        },
        || {
            let mut writer = Context::<Observed<B>>::new();
            let update = add::bind(&db, 0, 0, 30).unwrap().run(&mut writer, once);
            assert_eq!(
                (update.result, update.attempts, update.conflicts),
                (Ok(40), 1, 0)
            );
        },
    );
    assert_eq!(race.hints, [Single, Pair, Commit].repeat(limit as usize));
    assert!(race.before.ends_with(&[
        Event::ReadOut(Ok(10)),
        Event::Write(dst as usize, 11),
        Event::Wrote(Ok(())),
        Event::Commit,
    ]));
    let reason = if dst == 0 {
        ConflictReason::WriteLock
    } else {
        ConflictReason::Validation
    };
    let failed = Event::Committed(Err(Fault::Conflict(reason)));
    if dst == 0 {
        assert_eq!(race.after, [failed_cas::<B>(), failed]);
    } else {
        // Lock the blind destination, detect the stale source, restore
        // the original version before reporting the conflict.
        assert_eq!(
            race.after,
            [
                Event::version_load::<B>(0),
                Event::version_cas::<B>(0),
                Event::version_load::<B>(2),
                unlock::<B>(0),
                failed,
            ]
        );
    }
    let mut won = initial;
    won[0] = 40;
    let mut expected = won;
    let result = if limit == 1 {
        Err(Failure::RetryLimit { last: reason })
    } else {
        assert!(race.retry.contains(&Event::ReadOut(Ok(40))));
        assert!(race.retry.ends_with(&[
            Event::Atomic(Step::Store(41)),
            unlock::<B>(if dst == 0 { 4 } else { 2 }),
            Event::Committed(Ok(())),
        ]));
        expected[dst as usize] = 41;
        Ok(41)
    };
    assert_eq!(
        (report.result, report.attempts, report.conflicts),
        (result, limit, 1)
    );
    race.check(initial, won, expected);

    // Reuse the losing context, reading the destination before updating it.
    expected[dst as usize] += 2;
    let next = add::bind(&db, dst, dst, 2).unwrap().run(&mut cx, once);
    assert_eq!(next.result, Ok(expected[dst as usize]));
    assert_eq!(db.into_values().values, expected);
}

fn last_slot<B: Backend>(limit: u32) {
    let initial = [1, 90];
    let db = ops::Stm::<Observed<B>>::with_layout(ops::Layout::fixed(initial)).unwrap();
    let mut cx = Cx::new();
    let reserve = || ops::reserve::bind(&db, db.values().at(0).unwrap()).unwrap();
    let once = Policy::max_attempts(1).unwrap();
    let (report, race) = race(
        Event::Commit,
        limit,
        || reserve().run(&mut cx, Policy::max_attempts(limit).unwrap()),
        || assert_eq!(reserve().run(&mut Cx::new(), once).result, Ok(1)),
    );
    assert!(race.before.ends_with(&[
        Event::ReadOut(Ok(1)),
        Event::Write(0, 0),
        Event::Wrote(Ok(())),
        Event::Commit,
    ]));
    let reason = ConflictReason::WriteLock;
    assert_eq!(
        race.after,
        [
            failed_cas::<B>(),
            Event::Committed(Err(Fault::Conflict(reason))),
        ]
    );
    let result = if limit == 1 {
        assert_eq!(race.hints, [Single, Pair, Commit]);
        Err(Error::RetryLimit { last: reason })
    } else {
        // The static write bound remains one even when the retry skips
        // the write. It must go through ordinary commit without a CAS.
        assert_eq!(race.hints, [Single, Pair, Commit, Single, Commit]);
        assert!(race.retry.ends_with(&[
            Event::ReadOut(Ok(0)),
            Event::Commit,
            Event::Committed(Ok(())),
        ]));
        Ok(0)
    };
    assert_eq!(
        (report.result, report.attempts, report.conflicts),
        (result, limit, 1)
    );
    race.check(initial, [0, 90], [0, 90]);

    let short = once.with_instruction_budget(ops::reserve::K - 1);
    let (skipped, hints) = dispatch(|| reserve().run(&mut cx, short));
    assert_eq!(
        (skipped.result, skipped.attempts, skipped.conflicts),
        (Ok(0), 1, 0)
    );
    assert_eq!(hints, [Single, Commit]);
    // A duplicate publication of zero would still advance the version.
    let (next, events) = capture(|| Inc.run(&db, &mut cx, 1));
    assert_eq!(next.result, Ok(1));
    assert!(events.contains(&Event::version_cas::<B>(2)));
    assert_eq!(db.into_values(), initial);
}

fn pair_budget<B: Backend>(dst: u32) {
    use paired::{Context, Initial, Stm, add};

    let mut initial = [90; 65];
    initial[0] = 10;
    let db = Stm::<Observed<B>>::with_initial(Initial { values: initial }).unwrap();
    let mut cx = Context::<Observed<B>>::new();
    let update = add::bind(&db, 0, dst, 1).unwrap();
    let mut trace = Vec::new();
    for (id, budget, result) in [
        (0, add::K - 1, Err(Failure::Stm(Fault::Budget))),
        (1, add::K, Ok(11)),
    ] {
        let policy = Policy::max_attempts(2)
            .unwrap()
            .with_instruction_budget(budget);
        // Force metering even at K so a second debit on a hint miss fails.
        let ((report, events), hints) =
            dispatch(|| capture(|| update.run_metered(&mut cx, policy)));
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (result, 1, 0)
        );
        check_budget::<B>(&events, &hints, dst as usize, 11, id == 1);
        trace.extend(events.into_iter().map(|e| (id, e)));
    }
    let values = db.into_values().values;
    let mut expected = initial;
    expected[dst as usize] = 11;
    assert_eq!(values, expected);
    assert_eq!(history::failure(initial, &trace, Some(values)), None);
}

fn conditional_budget<B: Backend>() {
    use ops::reserve;

    let initial = [1, 90];
    let db = ops::Stm::<Observed<B>>::with_layout(ops::Layout::fixed(initial)).unwrap();
    let mut cx = Cx::new();
    let mut trace = Vec::new();
    for (id, budget, result) in [
        (0, reserve::K - 1, Err(Error::Budget)),
        (1, reserve::K, Ok(1)),
    ] {
        let policy = Policy::max_attempts(2)
            .unwrap()
            .with_instruction_budget(budget);
        let call = reserve::bind(&db, db.values().at(0).unwrap()).unwrap();
        let ((report, events), hints) = dispatch(|| capture(|| call.run(&mut cx, policy)));
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (result, 1, 0)
        );
        check_budget::<B>(&events, &hints, 0, 0, id == 1);
        trace.extend(events.into_iter().map(|e| (id, e)));
    }
    let values = db.into_values();
    assert_eq!(values, [0, 90]);
    assert_eq!(history::failure(initial, &trace, Some(values)), None);
}

fn check_budget<B: Backend>(
    events: &[Event],
    hints: &[Hint],
    dst: usize,
    value: u32,
    committed: bool,
) {
    let mut expected = vec![Event::Write(dst, value), Event::Wrote(Ok(()))];
    if committed {
        assert_eq!(hints, [Single, Pair, Commit]);
        expected.push(Event::Commit);
        // A blind destination needs an independent version load before
        // locking, then the original source still needs validation.
        if dst != 0 {
            expected.push(Event::version_load::<B>(0));
        }
        expected.push(Event::version_cas::<B>(0));
        if dst != 0 {
            expected.push(Event::version_load::<B>(0));
        }
        expected.extend([
            Event::Atomic(Step::Store(value)),
            unlock::<B>(2),
            Event::Committed(Ok(())),
        ]);
    } else {
        // Exhaustion at the return must discard the already staged value.
        assert_eq!(hints, [Single, Pair]);
        expected.extend([Event::Abort, Event::Aborted]);
    }
    assert!(events.ends_with(&expected), "{events:?}");
}

fn snapshots<B: Backend>() {
    let initial = [0, 100];
    let db = ops::Stm::<Observed<B>>::with_layout(ops::Layout::fixed(initial)).unwrap();
    let mut cx = Cx::new();
    let (report, race) = race(
        Event::Commit,
        1,
        || Sum(false).run(&db, &mut cx, 1),
        || assert_eq!(Inc.run(&db, &mut Cx::new(), 1).result, Ok(1)),
    );
    // The read-only result is explained by the snapshot before the writer.
    assert_eq!(race.hints, [ReadOnly]);
    assert_eq!(race.after, [Event::Committed(Ok(()))]);
    assert_eq!(report.result, Ok(100));
    race.check(initial, [1, 100], [1, 100]);
    assert_eq!(Inc.run(&db, &mut cx, 1).result, Ok(2));
    assert_eq!(db.into_values(), [2, 100]);
}

fn stale_candidate<B: Backend>() {
    let initial = [10, 90];
    let db = ops::Stm::<Observed<B>>::with_layout(ops::Layout::fixed(initial)).unwrap();
    let mut cx = Cx::new();
    let stop = Event::Atomic(Step::Candidate(0, 10));
    let (report, race) = race(
        stop,
        1,
        || Inc.run(&db, &mut cx, 1),
        || assert_eq!(Inc.run(&db, &mut Cx::new(), 1).result, Ok(11)),
    );
    assert_eq!(race.hints, [Single]);
    assert!(
        race.before
            .ends_with(&[Event::Read(0), Event::version_load::<B>(0), stop])
    );
    assert_eq!(
        race.after,
        [
            Event::version_load::<B>(2),
            Event::ReadOut(Err(Fault::Conflict(ConflictReason::Read))),
            Event::Abort,
            Event::Aborted,
        ]
    );
    assert_eq!(
        report.result,
        Err(Error::RetryLimit {
            last: ConflictReason::Read
        })
    );
    race.check(initial, [11, 90], [11, 90]);
    assert_eq!(Inc.run(&db, &mut cx, 1).result, Ok(12));
    assert_eq!(db.into_values(), [12, 90]);
}

#[test]
fn pair_aliases_and_conditional_writes_retry_with_fresh_values() {
    fn check<B: Backend>() {
        for limit in [1, 2] {
            for dst in [0, 64] {
                stale_pair::<B>(dst, limit);
            }
            last_slot::<B>(limit);
        }
    }
    check::<SsStm<Recorder>>();
    #[cfg(feature = "version-groups")]
    check::<Grouped>();
    #[cfg(feature = "version32")]
    check::<stm_backends::v32::model::SsStm<Recorder>>();
}

#[test]
fn budget_exhaustion_after_a_paired_write_preserves_values_and_versions() {
    fn check<B: Backend>() {
        for dst in [0, 64] {
            pair_budget::<B>(dst);
        }
        conditional_budget::<B>();
    }
    check::<SsStm<Recorder>>();
    #[cfg(feature = "version-groups")]
    check::<Grouped>();
    #[cfg(feature = "version32")]
    check::<stm_backends::v32::model::SsStm<Recorder>>();
}

#[test]
fn single_reads_reject_stale_candidates_and_read_only_commits_keep_the_snapshot() {
    snapshots::<SsStm<Recorder>>();
    stale_candidate::<SsStm<Recorder>>();
    #[cfg(feature = "version-groups")]
    {
        snapshots::<Grouped>();
        stale_candidate::<Grouped>();
    }
    #[cfg(feature = "version32")]
    {
        snapshots::<stm_backends::v32::model::SsStm<Recorder>>();
        stale_candidate::<stm_backends::v32::model::SsStm<Recorder>>();
    }
}

#[test]
fn false_hints_keep_write_obligations_and_restore_blind_locks() {
    use stm::Attempt;
    fn check<B: Backend>() {
        let initial = [10, 20];
        let db = Observed::<B>::init(initial);
        let mut scratch = B::scratch::<1, 1>();
        let (result, race) = race(
            Event::Commit,
            1,
            || {
                let mut tx = Observed::<B>::begin(&db, &mut scratch).unwrap();
                assert_eq!(tx.read_single(1), Ok(20));
                tx.write_after_single(0, 21).unwrap();
                tx.write_after_single(0, 22).unwrap();
                assert_eq!(tx.read_single(0), Ok(22));
                tx.commit_read_only()
            },
            || {
                let mut writer = B::scratch::<0, 1>();
                let mut tx = Observed::<B>::begin(&db, &mut writer).unwrap();
                tx.write(1, 30).unwrap();
                tx.commit().unwrap();
            },
        );
        assert_eq!(result, Err(Fault::Conflict(ConflictReason::Validation)));
        assert_eq!(B::last_conflict_slot(&scratch), Some(1));
        assert!(
            race.after
                .ends_with(&[unlock::<B>(0), Event::Committed(result)])
        );
        race.check(initial, [10, 30], [10, 30]);
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read_single(0), Ok(10));
        tx.write_after_single(0, 31).unwrap();
        tx.commit_read_only().unwrap();
        assert_eq!(B::into_values(db), [31, 30]);
    }
    check::<SsStm<Recorder>>();
    #[cfg(feature = "version32")]
    check::<stm_backends::v32::model::SsStm<Recorder>>();
}

#[test]
fn shared_read_only_dispatch_requires_a_successful_return_under_both_budget_paths() {
    use paired::{Context, Initial, Stm, get};
    fn check<B: Backend>() {
        let values = [10; 65];
        let db = Stm::<Observed<B>>::with_initial(Initial { values }).unwrap();
        let mut cx = Context::<Observed<B>>::new();
        let get = get::bind(&db, 0).unwrap();
        for (budget, metered, expected) in [
            (get::K - 1, false, Err(Failure::Stm(Fault::Budget))),
            (get::K, true, Ok(10)),
            (get::K, false, Ok(10)),
        ] {
            let policy = Policy::max_attempts(2)
                .unwrap()
                .with_instruction_budget(budget);
            let ((report, events), hints) = dispatch(|| {
                capture(|| {
                    if metered {
                        get.run_metered(&mut cx, policy)
                    } else {
                        get.run(&mut cx, policy)
                    }
                })
            });
            assert_eq!(
                (report.result, report.attempts, report.conflicts),
                (expected, 1, 0)
            );
            assert!(events.contains(&Event::ReadOut(Ok(10))));
            if expected.is_ok() {
                assert_eq!(hints, [Single, ReadOnly]);
                assert!(events.ends_with(&[Event::Commit, Event::Committed(Ok(()))]));
            } else {
                assert_eq!(hints, [Single]);
                assert!(events.ends_with(&[Event::Abort, Event::Aborted]));
            }
        }
        assert_eq!(db.into_values().values, values);
    }
    check::<SsStm<Recorder>>();
    #[cfg(feature = "version32")]
    check::<stm_backends::v32::model::SsStm<Recorder>>();
}

#[test]
fn tl2_shared_specializations_keep_every_prefix_opaque_across_a_competing_update() {
    use stm_backends::{Specialized, model::Tl2};
    fn check<B: Backend>() {
        use paired::{Context, Initial, Stm, add, get};
        let once = Policy::max_attempts(1).unwrap();
        let twice = Policy::max_attempts(2).unwrap();
        let initial = [10; 65];
        let db = Stm::<Observed<B>>::with_initial(Initial { values: initial }).unwrap();
        let mut cx = Context::<Observed<B>>::new();
        let increase = || {
            let mut rival = Context::<Observed<B>>::new();
            add::bind(&db, 0, 0, 1)
                .unwrap()
                .run(&mut rival, once)
                .result
                .unwrap()
        };
        let (report, history) = race(
            Event::Atomic(Step::Candidate(0, 10)),
            2,
            || get::bind(&db, 0).unwrap().run(&mut cx, twice),
            || assert_eq!(increase(), 11),
        );
        assert_eq!((report.result, report.conflicts), (Ok(11), 1));
        assert!(
            history
                .after
                .contains(&Event::ReadOut(Err(Fault::Conflict(ConflictReason::Read))))
        );
        let mut won = initial;
        won[0] = 11;
        history.check(initial, won, won);
        let (report, history) = race(
            Event::Commit,
            2,
            || add::bind(&db, 0, 0, 5).unwrap().run(&mut cx, twice),
            || assert_eq!(increase(), 12),
        );
        assert_eq!((report.result, report.conflicts), (Ok(17), 1));
        assert!(
            history
                .after
                .contains(&Event::Committed(Err(Fault::Conflict(
                    ConflictReason::Validation
                ))))
        );
        let mut changed = won;
        changed[0] = 12;
        let mut expected = changed;
        expected[0] = 17;
        history.check(won, changed, expected);
        assert_eq!(db.into_values().values, expected);
    }

    check::<Specialized<Tl2<Recorder>, false, false, false>>();
    check::<Specialized<Tl2<Recorder>, false, true, true>>();
    #[cfg(feature = "version-groups")]
    check::<
        Specialized<
            <stm_backends::GroupedTl2<Siblings> as stm_backends::model::FixedFixture>::Instrumented<
                Recorder,
            >,
            false,
            true,
            true,
        >,
    >();
}
