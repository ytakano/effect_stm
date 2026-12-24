//! Two separately joined worker pairs on the same owner. Enumerate the
//! Cartesian product, including schedules with a preemption on both sides.
//! No state merging or assumption of interchangeable worker scratch.
use super::*;
use crate::observe::capture;
use stm_host::Resumed;
use stm_spi::SegmentedRebase;

const PER_SIDE: usize = 1;

#[derive(Clone, Copy, Debug)]
struct Scenario {
    name: &'static str,
    before: Case,
    after: Case,
    fresh: bool,
}

fn scenarios() -> impl Iterator<Item = Scenario> {
    let case = |name| cases().into_iter().find(|c| c.0 == name).unwrap();
    let push = |v| User(Op::Push(record(v)));
    let old = cases().map(|before| {
        let after = match before.0 {
            "pair" | "abort-reader" | "abort-writer" | "writers" => {
                let actions = before.2.map(|a| match a {
                    User(Op::Replace(x, _, abort)) => {
                        let n = if x.left == 30 { 60 } else { 25 };
                        User(Op::Replace(record(n), record(100 - n), abort))
                    }
                    other => other,
                });
                Case("reverse", Full, actions)
            }
            "pop-pop" => case("push-push"),
            "push-push" => case("pop-pop"),
            "sum-pop" | "empty" | "pending-reuse" => case("empty"),
            "publish" | "rollback" | "inspect" | "inspect-rollback" => {
                Case("after-publication", One, [push(55), Inspect])
            }
            _ => unreachable!(),
        };
        Scenario {
            name: before.0,
            before,
            after,
            fresh: false,
        }
    });
    // With one empty segment two competing pushes fill the sole slot.
    // A new reservation after the cut can then race publication against
    // ordinary attempts, without admitting anyone during pending recovery.
    let fresh = [
        ("new-inspect", "inspect"),
        ("new-inspect-rollback", "inspect-rollback"),
        ("new-pending-reuse", "pending-reuse"),
        ("new-publish", "publish"),
        ("new-rollback", "rollback"),
    ]
    .map(|(name, next)| Scenario {
        name,
        before: Case("fill-first", Empty, [push(40), push(45)]),
        after: case(next),
        fresh: true,
    });
    old.into_iter().chain(fresh)
}

#[derive(Debug, PartialEq, Eq)]
struct Pair {
    first: Run,
    boundary: Image,
    bridge: Vec<Event>,
    second: Run,
    recovery: Vec<Event>,
    final_store: Image,
}

// Serial requests between the joined worker pairs (or after the second
// pair) also go through the real owner and backend. They have no competing
// trial, so the second position in the prefix checker remains empty.
#[derive(Clone, Copy, Debug)]
enum Serial {
    Shortage,
    Reserve,
    Publish,
}

impl Serial {
    fn failure(self, initial: Image, expected: Image, events: &[Event]) -> Option<usize> {
        let trace: Vec<_> = events.iter().map(|&e| (0, e)).collect();
        // Only table access mode matters to this part of the checker.
        let mode = match self {
            Self::Publish => Publish(false),
            _ => User(Op::Push(record(60))),
        };
        let commit = !matches!(self, Self::Shortage);
        let name = if matches!(self, Self::Reserve) {
            "reserve"
        } else {
            "serial"
        };
        let physical = check::table(Case(name, Pending, [mode, Inspect]), initial, &trace);
        let logical = history::failure_with(initial, &trace, None, |_, from, to| {
            commit && *from == initial && *to == expected
        });
        let terminal = if commit {
            Event::Committed(Ok(()))
        } else {
            Event::Aborted
        };
        physical
            .into_iter()
            .chain(logical)
            .min()
            .or_else(|| (events.last() != Some(&terminal)).then_some(events.len()))
    }

    fn run<T>(
        self,
        initial: Image,
        expected: Image,
        request: impl FnOnce() -> T,
    ) -> Result<(T, Vec<Event>), BadSerial> {
        let (result, events) = capture(|| instrument::request(false, request));
        if let Some(n) = self.failure(initial, expected, &events) {
            return Err(BadSerial(
                n,
                format!("{self:?} {initial:?} -> {expected:?}\n{events:#?}"),
            ));
        }
        Ok((result, events))
    }
}

struct BadSerial(usize, String);

fn recover<B: SegmentedBackend>(
    ready: stm_host::Prepared<'_, Db<B>>,
    state: &mut State,
    workers: &mut Workers<B>,
) -> Result<Vec<Event>, BadSerial> {
    let before = state.image();
    state.publish();
    let (report, trace) = Serial::Publish.run(before, state.image(), || {
        ready.publish(workers.management.get_mut().unwrap())
    })?;
    if (report.attempts, report.conflicts) != (1, 0) || report.result.is_err() {
        return Err(BadSerial(
            trace.len(),
            format!(
                "publication result {:?} attempts={} conflicts={}",
                report.result, report.attempts, report.conflicts
            ),
        ));
    }
    Ok(trace)
}

fn prepare<'a, B: SegmentedBackend>(
    db: &'a Db<B>,
    state: &mut State,
    workers: &mut Workers<B>,
    bridge: &mut Vec<Event>,
) -> Result<Right<'a, B>, BadSerial> {
    let push = Op::Push(record(60));
    let before = state.image();
    let (shortage, trace) = Serial::Shortage.run(before, before, || {
        call(
            db,
            workers.contexts[0].get_mut().unwrap(),
            push,
            Policy::max_attempts(1).unwrap(),
        )
    })?;
    let expected = state.apply(push, db.owner_id());
    let actual = snapshot(db);
    if (shortage.attempts, shortage.conflicts) != (1, 0)
        || shortage.result != expected
        || actual != before
    {
        return Err(BadSerial(
            trace.len(),
            format!("shortage {shortage:?} expected={expected:?} actual={actual:?}"),
        ));
    }
    let Err(shortage) = shortage.result else {
        return Err(BadSerial(trace.len(), "missing shortage".into()));
    };
    bridge.extend(trace);
    state.reserve();
    let manager = workers.management.get_mut().unwrap();
    let (r, trace) =
        Serial::Reserve.run(before, state.image(), || db.reserve(shortage, manager))?;
    let right = match r.result {
        Ok(Some(right)) if (r.attempts, r.conflicts) == (1, 0) => right,
        result => {
            return Err(BadSerial(
                trace.len(),
                format!(
                    "reservation {result:?} attempts={} conflicts={}",
                    r.attempts, r.conflicts
                ),
            ));
        }
    };
    let ready = right
        .prepare(manager)
        .map_err(|e| BadSerial(trace.len(), format!("initialization {e:?}")))?;
    let actual = snapshot(db);
    if actual != state.image() {
        return Err(BadSerial(
            trace.len(),
            format!("prepared actual={actual:?} expected={:?}", state.image()),
        ));
    }
    bridge.extend(trace);
    Ok(Some(ready))
}

#[derive(Debug)]
struct Failure {
    prefix: usize,
    choices: String,
    stage: &'static str,
    details: String,
}

impl Failure {
    fn record(&self, path: &Path) {
        fs::write(
            path,
            format!(
                "{}\nprefix={}\nstage={}\n{}",
                self.choices, self.prefix, self.stage, self.details
            ),
        )
        .unwrap();
    }
}

// The two negative tests change a real recovered right or a published
// cell, then use the same comparison and replay paths as the explorer.
#[derive(Clone, Copy)]
enum Damage {
    MissingRight,
    RecoveredValue,
}

fn connected(before: Image, after: Image, model: &State) -> bool {
    before == after && after == model.image() && covers(&after)
}

fn run_pair<B: SegmentedRebase>(
    c: Scenario,
    left: &str,
    right: &str,
    branches: Option<(&mut Vec<String>, &mut Vec<String>)>,
    damage: Option<Damage>,
) -> Result<Pair, Failure> {
    let (left_queue, right_queue) = match branches {
        Some((l, r)) => (Some(l), Some(r)),
        None => (None, None),
    };
    let mut state = State::new::<Observed<B>>();
    let mut db = Db::<Observed<B>>::try_new([0; 14], 1, state.budget).unwrap();
    let owner = db.owner_id();
    let mut workers = Workers::new();
    let pending = if c.fresh {
        None
    } else {
        setup(
            c.before,
            &db,
            &mut state,
            workers.management.get_mut().unwrap(),
        )
    };
    let limit = if c.name == "late-writers" {
        LIMIT
    } else {
        PER_SIDE
    };
    let (first, pending) = phase(&db, &workers, pending, c.before, limit, left, left_queue);
    let fail = |prefix, stage, info: String| Failure {
        prefix,
        stage,
        choices: format!("{} {} -", c.name, first.schedule.choices),
        details: format!("{first:#?}\n{info}"),
    };
    if first.initial != state.image() {
        return Err(fail(0, "initial", format!("expected={:?}", state.image())));
    }
    let mut state = check::validate(c.before, &state, &first)
        .map_err(|n| fail(n, "first history", String::new()))?;
    let cut = first.schedule.trace.len() + 1;
    if pending.is_some() != state.reserved {
        return Err(fail(
            cut,
            "before park",
            format!("reserved={} pending={pending:?}", state.reserved),
        ));
    }
    if let Some(p) = pending {
        p.park()
            .map_err(|right| fail(cut, "park", format!("{right:?}")))?;
    }
    db.rebase()
        .map_err(|e| fail(cut, "maintenance", format!("{e:?}")))?;
    let boundary = snapshot(&db);
    if owner != db.owner_id() || !connected(first.final_store, boundary, &state) {
        return Err(fail(
            cut,
            "boundary",
            format!(
                "restarted={boundary:?} owner={owner} actual={}",
                db.owner_id()
            ),
        ));
    }

    if matches!(damage, Some(Damage::MissingRight)) {
        assert!(matches!(db.resume_growth(), Ok(Some(Resumed::Prepared(_)))));
    }
    let mut bridge = match db.resume_growth() {
        Ok(Some(Resumed::Prepared(p))) if state.reserved => recover(p, &mut state, &mut workers)
            .map_err(|BadSerial(n, info)| fail(cut + n, "resumed publication", info))?,
        Ok(None) if !state.reserved => Vec::new(),
        Err(e) => return Err(fail(cut, "resume", format!("{e:?}"))),
        Ok(other) => {
            return Err(fail(
                cut,
                "resume right",
                format!("reserved={} resumed={}", state.reserved, other.is_some()),
            ));
        }
    };
    let resumed = cut + bridge.len();
    if !matches!(db.resume_growth(), Ok(None)) {
        return Err(fail(resumed, "duplicate resume", format!("{bridge:#?}")));
    }
    let actual = snapshot(&db);
    if actual != state.image() {
        return Err(fail(
            resumed,
            "resumed state",
            format!(
                "{bridge:#?}\nactual={actual:?} expected={:?}",
                state.image()
            ),
        ));
    }
    let pending = if c.fresh {
        prepare(&db, &mut state, &mut workers, &mut bridge).map_err(|BadSerial(n, info)| {
            fail(
                cut + bridge.len() + n,
                "new reservation",
                format!("{bridge:#?}\n{info}"),
            )
        })?
    } else {
        None
    };
    let (second, pending) = phase(&db, &workers, pending, c.after, limit, right, right_queue);
    let second_failure = |n, stage, info: String| Failure {
        prefix: cut + bridge.len() + n,
        stage,
        choices: format!(
            "{} {} {}",
            c.name, first.schedule.choices, second.schedule.choices
        ),
        details: format!("{first:#?}\nrestarted={boundary:?}\n{bridge:#?}\n{second:#?}\n{info}"),
    };
    if second.initial != state.image() {
        return Err(second_failure(
            0,
            "second initial",
            format!("expected={:?}", state.image()),
        ));
    }
    let mut state = check::validate(c.after, &state, &second)
        .map_err(|n| second_failure(n, "second history", String::new()))?;
    let joined = second.schedule.trace.len();
    if pending.is_some() != state.reserved {
        return Err(second_failure(
            joined,
            "before recovery",
            format!("reserved={} pending={pending:?}", state.reserved),
        ));
    }
    let recovery = match pending {
        Some(p) => recover(p, &mut state, &mut workers).map_err(|BadSerial(n, info)| {
            second_failure(joined + n, "recovery publication", info)
        })?,
        None => Vec::new(),
    };
    let end = joined + recovery.len();
    if !matches!(db.resume_growth(), Ok(None)) {
        return Err(second_failure(
            end,
            "duplicate recovery",
            format!("{recovery:#?}"),
        ));
    }
    if matches!(damage, Some(Damage::RecoveredValue)) {
        use stm_spi::{Attempt, SegmentedStore};
        let mut scratch = B::scratch::<1, 1>();
        let mut tx = db.begin(&mut scratch).unwrap();
        tx.write(19, 99).unwrap();
        tx.commit().unwrap();
    }
    let final_store = snapshot(&db);
    if final_store != state.image() || !covers(&final_store) {
        return Err(second_failure(
            end,
            "recovered state",
            format!(
                "{recovery:#?}\nactual={final_store:?} expected={:?}",
                state.image()
            ),
        ));
    }
    for (id, cx) in workers.contexts.into_iter().enumerate() {
        let op = Op::Sum(false);
        let r = call(
            &db,
            &mut cx.into_inner().unwrap(),
            op,
            Policy::max_attempts(1).unwrap(),
        );
        let expected = state.apply(op, owner);
        let actual = snapshot(&db);
        if (r.result, r.attempts, r.conflicts) != (expected, 1, 0) || actual != final_store {
            return Err(second_failure(
                end,
                "reuse",
                format!(
                    "worker={id} result={r:?} expected={expected:?} actual={actual:?} before={final_store:?}"
                ),
            ));
        }
    }
    Ok(Pair {
        first,
        boundary,
        bridge,
        second,
        recovery,
        final_store,
    })
}

#[derive(Default)]
struct Stats {
    by_switches: [[usize; PER_SIDE + 1]; PER_SIDE + 1],
    prefixes: [usize; 4],
    conflicts: [[usize; 2]; 2],
    late: [[usize; 2]; 2],
    explicit: [usize; 2],
    inspect: [[usize; 2]; 2],
    inspect_conflicts: [usize; 2],
    resumed: usize,
    recovered: usize,
    both_conflict: usize,
    left: usize,
}

impl Stats {
    fn record(&mut self, c: Scenario, r: &Pair) -> bool {
        let counts = &mut self.by_switches[r.first.schedule.switches][r.second.schedule.switches];
        *counts += 1;
        self.prefixes[1] += r.bridge.len();
        self.prefixes[3] += r.recovery.len();
        self.resumed += usize::from(r.boundary[5] != 0);
        self.recovered += usize::from(!r.recovery.is_empty());
        let mut conflict = [false; 2];
        for (side, (case, wave)) in [(c.before, &r.first), (c.after, &r.second)]
            .into_iter()
            .enumerate()
        {
            self.prefixes[2 * side] += wave.schedule.trace.len();
            for (id, report) in wave.results.iter().enumerate() {
                if report.conflicts > 0 {
                    conflict[side] = true;
                    self.conflicts[side][id] += 1;
                    if wave.schedule.trace.contains(&(id, Event::Wrote(Ok(())))) {
                        self.late[side][id] += 1;
                    }
                }
                if matches!(report.result, Err(SegmentedError::Stm(Error::Aborted(_)))) {
                    self.explicit[side] += 1;
                }
                if matches!(case.2[id], Inspect) {
                    count_inspect(&mut self.inspect[side], report);
                }
            }
            if let [Publish(_), Inspect] = case.2 {
                self.inspect_conflicts[side] += inspect_conflict(wave);
            }
        }
        self.both_conflict += usize::from(conflict == [true, true]);
        *counts == 1
    }
}

fn exhaust<B: SegmentedRebase>() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/stm-rebase-opacity");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{}.txt", B::ID));
    let mut log = BufWriter::new(fs::File::create(&file).unwrap());
    writeln!(log, "# {} SeqCst slots=22 sides=2 workers_per_side=2 attempts=1 retries=0 max_preemptions_per_side={PER_SIDE} forced_switches_excluded=true", B::ID).unwrap();
    let mut total = 0;
    let mut prefixes = 0;
    let mut shortest = None;
    for c in scenarios() {
        let mut stats = Stats::default();
        let mut left = vec![String::new()];
        writeln!(log, "# {c:?}").unwrap();
        while let Some(mut first) = left.pop() {
            stats.left += 1;
            let mut right = vec![String::new()];
            while let Some(second) = right.pop() {
                let pair =
                    match run_pair::<B>(c, &first, &second, Some((&mut left, &mut right)), None) {
                        Ok(r) => r,
                        Err(f) => {
                            if shortest.is_none_or(|n| n > f.prefix) {
                                shortest = Some(f.prefix);
                                f.record(&file.with_extension("failure.txt"));
                            }
                            first = f.choices.split_whitespace().nth(1).unwrap().to_owned();
                            continue;
                        }
                    };
                let before = &pair.first.schedule.choices;
                let after = &pair.second.schedule.choices;
                // Only the first visit generates branches in the first half.
                // Replay its complete choices for each remaining suffix.
                if second.is_empty() {
                    first.clone_from(before);
                } else {
                    assert_eq!(&first, before);
                }
                writeln!(log, "{} {before} {after}", c.name).unwrap();
                if stats.record(c, &pair) {
                    assert_eq!(run_pair::<B>(c, before, after, None, None).unwrap(), pair);
                }
            }
        }
        let completed = stats.by_switches.iter().flatten().sum::<usize>();
        let count = stats.prefixes.iter().sum::<usize>() + completed;
        total += completed;
        prefixes += count;
        write!(log, "# {} completed={completed} left={} by_preemptions={:?} prefixes={count} events={:?} conflicts={:?} after_write={:?} explicit={:?} inspect_k={:?} both_conflict={} resumed={} recovered={}",
            c.name,stats.left,stats.by_switches,stats.prefixes,stats.conflicts,stats.late,stats.explicit,stats.inspect,stats.both_conflict,stats.resumed,stats.recovered).unwrap();
        if deferred_clock::<B>() {
            write!(log, " inspect_read_conflicts={:?}", stats.inspect_conflicts).unwrap();
        }
        writeln!(log).unwrap();
        log.flush().unwrap();
        if shortest.is_none() {
            assert!(stats.by_switches.iter().flatten().all(|&x| x > 0));
            for (side, case) in [c.before, c.after].into_iter().enumerate() {
                if let [Publish(rollback), Inspect] = case.2 {
                    inspect_coverage::<B>(
                        stats.inspect[side],
                        stats.inspect_conflicts[side],
                        rollback,
                    );
                }
            }
            match c.name {
                "writers" => {
                    assert!(stats.conflicts.iter().flatten().all(|&n| n > 0));
                    assert!(stats.both_conflict > 0);
                }
                "abort-reader" | "abort-writer" => assert!(stats.explicit.iter().all(|&n| n > 0)),
                "inspect-rollback" | "rollback" => assert_eq!(stats.resumed, completed),
                "new-inspect-rollback" | "new-rollback" => assert_eq!(stats.recovered, completed),
                _ => {}
            }
        }
    }
    writeln!(
        log,
        "# completed={total} prefixes={prefixes} cutoff=0 shortest_failure={shortest:?}"
    )
    .unwrap();
    log.flush().unwrap();
    assert_eq!(shortest, None, "see {}", file.display());
}

fn late_writers() -> Scenario {
    Scenario {
        name: "late-writers",
        ..scenarios().find(|c| c.name == "writers").unwrap()
    }
}

// With NOrec, a single preemption lets the competing writer run to
// completion without any intervening writes between its reads and CAS.
// Pause A after staging its first field. Run B through its first lock
// CAS, then let A conflict while B holds the lock. Exercise both orders.
fn targeted<B: SegmentedRebase>() {
    let c = late_writers();
    let example = run_pair::<B>(c, "", "", None, None).unwrap();
    let prefixes = |run: &Run| {
        [0, 1].map(|id| {
            let next = 1 - id;
            let events = |worker| {
                run.schedule
                    .trace
                    .iter()
                    .filter_map(move |&(w, e)| (w == worker).then_some(e))
            };
            let count = events(id).position(|e| e == Event::Wrote(Ok(()))).unwrap() + 1;
            let staged = id.to_string().repeat(count);
            // Exclude participant and snapshot registration at begin.
            let mut updates = events(next);
            let commit = updates.position(|e| e == Event::Commit).unwrap() + 1;
            let acquire = updates.position(Event::acquired).unwrap() + 1;
            let locked = next.to_string().repeat(commit + acquire);
            format!("{staged}{locked}{id}")
        })
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/stm-rebase-opacity");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{}.late.txt", B::ID));
    let mut log = BufWriter::new(fs::File::create(&file).unwrap());
    writeln!(log, "# {} SeqCst slots=22 sides=2 workers_per_side=2 attempts=1 retries=0 preemptions_per_side=2 forced_switches_excluded=true", B::ID).unwrap();
    let mut total = 0;
    let mut checked = 0;
    let mut late = [[0; 2]; 2];
    for left in prefixes(&example.first) {
        // A Multiverse loser registers in the next wave. Recompute both
        // switch positions using the actual contexts after this first wave.
        let resumed = run_pair::<B>(c, &left, "", None, None).unwrap();
        for right in prefixes(&resumed.second) {
            let p = run_pair::<B>(c, &left, &right, None, None).unwrap_or_else(|f| {
                f.record(&file.with_extension("failure.txt"));
                panic!("{f:?}")
            });
            writeln!(
                log,
                "{} {} {}",
                c.name, p.first.schedule.choices, p.second.schedule.choices
            )
            .unwrap();
            for (side, run) in [&p.first, &p.second].into_iter().enumerate() {
                let trace = &run.schedule.trace;
                let loser = trace[0].0;
                let winner = 1 - loser;
                assert_eq!(run.schedule.switches, 2);
                assert!(run.results[winner].result.is_ok());
                assert_eq!(run.results[loser].conflicts, 1);
                assert!(trace.contains(&(loser, Event::Wrote(Ok(())))));
                if B::ID.starts_with("2plsf-") {
                    // Only the losing writer encounters a conflict. It
                    // announces priority one again after maintenance.
                    assert!(trace.contains(&(loser, Event::version_cas::<B>(1))));
                    for rank in [1, 0] {
                        let store = if B::ID.ends_with("-64") {
                            Step::Store64(rank.into())
                        } else {
                            Step::Store(rank)
                        };
                        assert!(trace.contains(&(loser, Event::Atomic(store))));
                    }
                }
                late[side][loser] += 1;
                checked += trace.len();
            }
            if B::ID.starts_with("multiverse-") {
                let first_loser = p.first.schedule.trace[0].0;
                assert!(
                    p.second
                        .schedule
                        .trace
                        .contains(&(first_loser, Event::version_cas::<B>(0)))
                );
            }
            total += 1;
            checked += 1;
        }
    }
    assert_eq!(late, [[2, 2]; 2]);
    writeln!(
        log,
        "# completed={total} prefixes={checked} after_write={late:?} cutoff=0 shortest_failure=None"
    )
    .unwrap();
    log.flush().unwrap();
}

#[test]
fn both_writers_stage_updates_before_and_after_rebase() {
    targeted::<Tl2<Recorder>>();
    targeted::<Norec<Recorder>>();
    #[cfg(feature = "version32")]
    {
        targeted::<stm_backends::v32::model::Tl2<Recorder>>();
        targeted::<stm_backends::v32::model::Norec<Recorder>>();
    }
    targeted::<Dctl<Recorder>>();
    targeted::<Dcotl<Recorder>>();
    targeted::<TwoPlsf<Recorder>>();
    targeted::<Multiverse<Recorder>>();
    #[cfg(feature = "version32")]
    {
        targeted::<stm_backends::v32::model::Dctl<Recorder>>();
        targeted::<stm_backends::v32::model::Dcotl<Recorder>>();
        targeted::<stm_backends::v32::model::TwoPlsf<Recorder>>();
        targeted::<stm_backends::v32::model::Multiverse<Recorder>>();
    }
}

// A quick check of both serial orders, including the new reservation
// after maintenance. No prefix from this check enters the search totals.
#[test]
fn publication_and_recovery_in_both_orders() {
    fn serial<B: SegmentedRebase>() {
        for c in scenarios().filter(|c| c.name.contains("inspect")) {
            let side = usize::from(c.fresh);
            let mut stats = Stats::default();
            for first in ["0", "1"] {
                let pair = run_pair::<B>(c, first, first, None, None).unwrap();
                stats.record(c, &pair);
            }
            inspect_coverage::<B>(
                stats.inspect[side],
                stats.inspect_conflicts[side],
                c.name.ends_with("rollback"),
            );
        }
    }
    serial::<Dctl<Recorder>>();
    serial::<Dcotl<Recorder>>();
    serial::<TwoPlsf<Recorder>>();
    serial::<Multiverse<Recorder>>();
    #[cfg(feature = "version32")]
    {
        serial::<stm_backends::v32::model::Dctl<Recorder>>();
        serial::<stm_backends::v32::model::Dcotl<Recorder>>();
        serial::<stm_backends::v32::model::TwoPlsf<Recorder>>();
        serial::<stm_backends::v32::model::Multiverse<Recorder>>();
    }
}

fn replay_line<B: SegmentedRebase>(
    selection: &str,
    damage: Option<Damage>,
) -> Result<(Scenario, Pair), Failure> {
    let mut fields = selection.split_whitespace();
    let name = fields.next().unwrap();
    let left = fields.next().unwrap();
    let right = fields.next().unwrap();
    assert!(fields.next().is_none());
    let c = scenarios()
        .chain([late_writers()])
        .find(|c| c.name == name)
        .unwrap();
    let r = run_pair::<B>(c, left, if right == "-" { "" } else { right }, None, damage)?;
    assert_eq!(r.first.schedule.choices, left);
    if right != "-" {
        assert_eq!(r.second.schedule.choices, right);
    }
    Ok((c, r))
}

fn replay<B: SegmentedRebase>() {
    let selection = std::env::var("STM_REPLAY").unwrap();
    let (c, r) = replay_line::<B>(&selection, None).unwrap();
    eprintln!("{c:#?}\n{r:#?}");
}

#[test]
fn retained_failures_replay_with_and_without_the_defect() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/stm-rebase-negative");
    fs::create_dir_all(&dir).unwrap();
    for (name, damage, stage) in [
        ("rollback", Damage::MissingRight, "resume"),
        ("new-rollback", Damage::RecoveredValue, "recovered state"),
    ] {
        let c = scenarios().find(|c| c.name == name).unwrap();
        let failure = run_pair::<Tl2<Recorder>>(c, "", "", None, Some(damage)).unwrap_err();
        let file = dir.join(format!("{name}.failure.txt"));
        failure.record(&file);
        let saved = fs::read_to_string(file).unwrap();
        let line = saved.lines().next().unwrap();
        assert_eq!(line.ends_with(" -"), name == "rollback");
        assert!(saved.contains(&format!("stage={stage}\n")));
        let repeated = replay_line::<Tl2<Recorder>>(line, Some(damage)).unwrap_err();
        assert_eq!(repeated.choices, line);
        assert_eq!(repeated.prefix, failure.prefix);
        assert_eq!(repeated.stage, stage);
        replay_line::<Tl2<Recorder>>(line, None).unwrap();
    }
}

#[test]
fn reject_publication_of_uninitialized_data_after_a_recovered_failure() {
    let c = scenarios().find(|c| c.name == "new-rollback").unwrap();
    let pair = run_pair::<Norec<Recorder>>(c, "", "", None, None).unwrap();
    let initial = pair.second.final_store;
    assert_eq!(initial[4], 1);
    assert_eq!(pair.final_store[4], 2);
    let mut trace = pair.recovery;
    let failure = |trace: &[Event]| Serial::Publish.failure(initial, pair.final_store, trace);
    assert_eq!(failure(&trace), None);
    let index = trace.iter().position(|&e| e == Event::Commit).unwrap();
    trace.splice(index..index, [Event::Write(19, 99), Event::Wrote(Ok(()))]);
    assert_eq!(failure(&trace), Some(trace.len()));
}

#[test]
fn reject_a_stale_boundary_and_an_aborted_read_after_the_cut() {
    let c = scenarios().find(|c| c.name == "abort-reader").unwrap();
    let mut pair = run_pair::<Tl2<Recorder>>(c, "", "", None, None).unwrap();
    let mut state = State::new::<Observed<Tl2<Recorder>>>();
    state.apply(Op::Push(record(40)), 0).unwrap();
    state.reserve();
    state.publish();
    state.apply(Op::Push(record(60)), 0).unwrap();
    let before = check::validate(c.before, &state, &pair.first).unwrap();
    assert!(connected(pair.first.final_store, pair.boundary, &before));
    for slot in 0..22 {
        let mut damaged = pair.boundary;
        damaged[slot] ^= 1;
        assert!(!connected(pair.first.final_store, damaged, &before));
    }
    let trace = &mut pair.second.schedule.trace;
    let slot = trace
        .iter()
        .position(|e| *e == (1, Event::Read(15)))
        .unwrap();
    let response = slot
        + trace[slot..]
            .iter()
            .position(|(_, e)| matches!(e, Event::ReadOut(_)))
            .unwrap();
    assert_eq!(trace[response].1, Event::ReadOut(Ok(40)));
    trace[response].1 = Event::ReadOut(Ok(70));
    assert_eq!(
        check::validate(c.after, &before, &pair.second).unwrap_err(),
        response + 1
    );
}

macro_rules! suite {
    ($backend:ident,$test:ident,$replay:ident) => {
        #[test]
        fn $test() {
            exhaust::<$backend<Recorder>>();
        }
        #[test]
        #[ignore = "manual replay from target/stm-rebase-opacity"]
        fn $replay() {
            replay::<$backend<Recorder>>();
        }
    };
}
#[cfg(feature = "version32")]
suite!(Tl2Narrow, exhaustive_rebase_tl2, replay_rebase_tl2);
#[cfg(feature = "version32")]
suite!(NorecNarrow, exhaustive_rebase_norec, replay_rebase_norec);
#[cfg(feature = "version32")]
suite!(DctlNarrow, exhaustive_rebase_dctl, replay_rebase_dctl);
#[cfg(feature = "version32")]
suite!(DcotlNarrow, exhaustive_rebase_dcotl, replay_rebase_dcotl);
#[cfg(feature = "version32")]
suite!(TwoPlsfNarrow, exhaustive_rebase_2plsf, replay_rebase_2plsf);
#[cfg(feature = "version32")]
suite!(
    MultiverseNarrow,
    exhaustive_rebase_multiverse,
    replay_rebase_multiverse
);
suite!(Tl2, exhaustive_rebase_tl2_wide, replay_rebase_tl2_wide);
suite!(
    Norec,
    exhaustive_rebase_norec_wide,
    replay_rebase_norec_wide
);
suite!(Dctl, exhaustive_rebase_dctl_wide, replay_rebase_dctl_wide);
suite!(
    Dcotl,
    exhaustive_rebase_dcotl_wide,
    replay_rebase_dcotl_wide
);
suite!(
    TwoPlsf,
    exhaustive_rebase_2plsf_wide,
    replay_rebase_2plsf_wide
);
suite!(
    Multiverse,
    exhaustive_rebase_multiverse_wide,
    replay_rebase_multiverse_wide
);
