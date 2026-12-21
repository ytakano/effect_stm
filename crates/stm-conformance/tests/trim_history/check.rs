//! Snapshot lifetimes follow admission and release. Commit order can differ
//! from either, so check both serializations against the same SPI history.
use super::*;
use Event::*;
use Mark::*;

#[derive(Default)]
struct AttemptLog {
    started: bool,
    entered: bool,
    terminal: Option<Event>,
    released: bool,
    answer: Option<Answer>,
    drops: usize,
    visible: usize,
    generation: Option<u32>,
    inspected: usize,
    read: Option<usize>,
    write: Option<(usize, u32)>,
    fault: Option<Fault>,
    writes: [Option<u32>; MAX],
    // A non-overlapping DCTL reader must conflict with a distinct
    // writer at the current tick on its first read of a changed word.
    same_tick: [bool; MAX],
    concurrent: bool,
    retired: bool,
}

impl AttemptLog {
    fn spi(&mut self, action: Action, event: Event, scheme: Scheme) -> bool {
        let inspecting = matches!(action, Inspect(_));
        let generation = scheme.base() + 13;
        if self.terminal.is_some() || !self.entered {
            return false;
        }
        match event {
            Atomic(Step::Candidate(slot, _)) => return slot < self.visible && self.fault.is_none(),
            Atomic(_) | Began(Ok(())) | Abort => {}
            Began(Err(f @ Fault::Conflict(ConflictReason::Begin))) if self.concurrent => {
                self.fault = Some(f);
            }
            Read(slot) if slot < self.visible && self.fault.is_none() => {
                if self.generation.is_some() {
                    if slot != generation {
                        return false;
                    }
                } else if inspecting {
                    let expected = if self.inspected == 0 {
                        scheme.base() + 4
                    } else {
                        self.inspected - 1
                    };
                    if slot != expected {
                        return false;
                    }
                    self.inspected += 1;
                }
                self.read = Some(slot);
            }
            ReadOut(result) => {
                let Some(slot) = self.read.take() else {
                    return false;
                };
                if self.same_tick[slot] && self.writes[slot].is_none() {
                    self.fault = Some(Fault::Conflict(ConflictReason::Read));
                    return result == Err(self.fault.unwrap());
                }
                match result {
                    Ok(word) => {
                        if let Some(snapshot) = self.generation.take()
                            && word != snapshot
                        {
                            // The only legal continuation is an abort. No
                            // operation from the user body may be observed.
                            self.fault = Some(Fault::Conflict(ConflictReason::Begin));
                        }
                    }
                    Err(f @ Fault::Conflict(_)) if self.concurrent => self.fault = Some(f),
                    Err(_) => return false,
                }
            }
            Write(slot, value)
                if slot < self.visible
                    && !inspecting
                    && self.fault.is_none()
                    && self.generation.is_none() =>
            {
                self.write = Some((slot, value));
            }
            Wrote(result) => {
                let Some((slot, value)) = self.write.take() else {
                    return false;
                };
                if action == TrimWriteFault && slot == scheme.metadata() {
                    self.fault = Some(Fault::WriteFull);
                    return result == Err(Fault::WriteFull);
                }
                self.writes[slot] = Some(value);
                return result.is_ok();
            }
            Commit => {
                return self.fault.is_none()
                    && self.generation.is_none()
                    && !matches!(action, Pop(true) | Inspect(true));
            }
            Committed(result) => {
                if matches!(action, TrimCommitFault | Publish(true)) {
                    if result != Err(Fault::Conflict(ConflictReason::Validation))
                        || self.writes[scheme.base() + 4].is_none()
                        || self.writes[generation].is_none()
                    {
                        return false;
                    }
                } else if let Err(f) = result {
                    if !matches!(f, Fault::Conflict(_)) || !self.concurrent {
                        return false;
                    }
                    self.fault = Some(f);
                }
            }
            Aborted => {
                if self.fault.is_none()
                    && (self.generation.is_some()
                        || action == Pop(true) && self.writes[scheme.base() + 3].is_none())
                {
                    return false;
                }
            }
            _ => return false,
        }
        if event.terminal() {
            if inspecting && self.fault.is_none() && self.inspected != self.visible + 1 {
                return false;
            }
            self.terminal = Some(event);
        }
        true
    }

    fn committed(&self) -> bool {
        self.terminal == Some(Committed(Ok(())))
    }

    // Compare the API response and *every* word after this operation,
    // including the invisible tail retained in the SPI projection.
    fn replay(&self, action: Action, state: &mut State) -> bool {
        let Some(answer) = self.answer else {
            return false;
        };
        if !self.entered {
            return true; // Manager refusal checked at the point of return.
        }
        if !self.committed()
            && (matches!(action, Publish(_)) || self.writes[state.scheme.base() + 13].is_some())
        {
            state.issued += 1;
        }
        if let Some(Fault::Conflict(reason)) = self.fault {
            return answer == Answer::conflict(action, reason) && !self.committed();
        }
        let mut next = *state;
        let mut expected = next.apply(action);
        if self.retired {
            expected = Answer::Trimmed(Ok(TrimOutcome::Retired {
                id: 1,
                bytes: state.bytes,
            }));
        }
        if answer != expected || self.committed() != expected.success() {
            return false;
        }
        if !self.committed() {
            return action != TrimWriteFault || self.fault == Some(Fault::WriteFull);
        }
        if !self.matches_image(state, &next) {
            return false;
        }
        *state = next;
        true
    }

    fn matches_image(&self, state: &State, next: &State) -> bool {
        let mut words = state.image();
        for (word, written) in words.iter_mut().zip(self.writes) {
            if let Some(value) = written {
                *word = value;
            }
        }
        words == next.image()
    }
}

struct Owner {
    case: Case,
    // Only the installed prefix, saved generations and active table
    // generation are used here. SPI commits may still be awaiting install.
    table: State,
    logs: [AttemptLog; 2],
    manager: Option<usize>,
    retiring: Option<usize>,
    probe_due: Option<usize>,
}

impl Owner {
    fn install_trim(&mut self, id: usize) -> bool {
        let b = self.table.scheme.base();
        let log = &self.logs[id];
        if !log.committed()
            || self.manager != Some(id)
            || self.retiring.is_some()
            || self.table.k != 2
            || ![
                b + 3,
                b + 4,
                b + 7,
                b + 8,
                b + 13,
                self.table.scheme.metadata(),
            ]
            .iter()
            .all(|&slot| log.writes[slot].is_some())
        {
            return false;
        }
        self.table.k = 1;
        self.table.saved = 1;
        self.table.table_generation = log.writes[b + 13].unwrap();
        self.manager = None;
        self.retiring = Some(id);
        true
    }

    fn accept(&mut self, id: usize, mark: Mark) -> bool {
        let action = self.case.2[id];
        let [left, right] = &mut self.logs;
        let (log, other) = if id == 0 {
            (left, right)
        } else {
            (right, left)
        };
        let pinned = other.entered && !other.released && !self.case.2[1 - id].management();
        let width = self.table.scheme.width();
        let b = self.table.scheme.base();
        if let Some(expected_id) = self.probe_due.take() {
            let status = self
                .manager
                .is_none()
                .then(|| self.table.status(self.retiring.is_some()));
            return id == expected_id && mark == Probe(status);
        }
        if mark == Invoke && !log.started {
            log.started = true;
            return true;
        }
        if !log.started || log.answer.is_some() {
            return false;
        }
        match mark {
            Acquired(tags) => {
                let staged = matches!(action, Publish(_));
                if log.entered
                    || action.management() && (self.manager.is_some() || self.retiring.is_some())
                    || action == Cancel && log.drops != width
                    || tags != self.table.tags(staged)
                {
                    return false;
                }
                if action.management() {
                    self.manager = Some(id);
                } else {
                    log.generation = Some(self.table.table_generation);
                }
                log.visible = self.table.len() + usize::from(staged) * width;
                log.entered = true;
                if self.table.deferred && other.committed() {
                    log.same_tick = other.writes.map(|write| write.is_some());
                }
                if other.entered && other.terminal.is_none() {
                    log.concurrent = true;
                    other.concurrent = true;
                }
            }
            Spi(event) => {
                if !log.spi(action, event, self.table.scheme) {
                    return false;
                }
                if event.terminal() {
                    self.probe_due = Some(id);
                    if !action.management() {
                        log.released = true;
                    }
                    // No normal operation can change the hidden candidate.
                    if log.committed() && matches!(action, Publish(_)) {
                        let mut next = self.table;
                        next.apply(action);
                        if !log.matches_image(&self.table, &next) {
                            return false;
                        }
                    }
                }
            }
            Retiring => {
                if pinned || !action.trim() || !self.install_trim(id) {
                    return false;
                }
                self.probe_due = Some(id);
            }
            Dropped(tag) => {
                if log.drops >= width {
                    return false;
                }
                let start = if action == Cancel && !log.entered && self.table.reserved {
                    2 * width
                } else if self.retiring == Some(id) && !log.retired {
                    if self.case.1 == Readd {
                        2 * width
                    } else {
                        width
                    }
                } else {
                    return false;
                };
                log.drops += 1;
                self.probe_due = Some(id);
                return usize::from(tag) == start + log.drops;
            }
            Released if action.management() && log.terminal.is_some() && !log.released => {
                log.released = true;
                if self.retiring == Some(id) {
                    if log.drops != width {
                        return false;
                    }
                    self.retiring = None;
                } else if self.manager != Some(id) {
                    return false;
                } else if action.trim() && log.committed() && log.writes[b + 4].is_some() {
                    log.retired = true;
                    if !pinned || !self.install_trim(id) {
                        return false;
                    }
                } else {
                    self.manager = None;
                    if log.committed() && matches!(action, Publish(_) | Reserve | Cancel) {
                        self.table.apply(action);
                    }
                }
                self.probe_due = Some(id);
            }
            Returned(report) => {
                let answer = if log.entered {
                    if !log.released {
                        return false;
                    }
                    report.answer
                } else if !action.management() || action == Cancel && log.drops != width {
                    return false;
                } else if self.manager.is_some() {
                    Answer::conflict(action, ConflictReason::Begin)
                } else if self.retiring.is_some() && action.trim() {
                    Answer::Trimmed(Err(GrowthError::InProgress))
                } else if self.retiring.is_some() && action == Reserve {
                    Answer::Managed(Err(GrowthError::InProgress))
                } else {
                    return false;
                };
                log.answer = Some(answer);
                return answer.report() == report;
            }
            _ => return false,
        }
        true
    }
}

pub(super) fn validate(case: Case, initial: State, run: &Run) -> Result<State, usize> {
    let mut owner = Owner {
        case,
        table: initial,
        logs: Default::default(),
        manager: None,
        retiring: None,
        probe_due: None,
    };
    let mut projected = Vec::new();
    let mut source = Vec::new();
    for (index, &(id, mark)) in run.trace.iter().enumerate() {
        if id >= 2 || !owner.accept(id, mark) {
            let earliest = history::failure(initial.image(), &projected, None)
                .map_or(index + 1, |prefix| source[prefix - 1]);
            return Err(earliest);
        }
        let mut record = |event| {
            projected.push((id, event));
            source.push(index + 1);
        };
        match mark {
            Invoke => record(Begin),
            #[cfg(feature = "model")]
            Acquired(_) => record(TableAcquired),
            Spi(event) => {
                #[cfg(feature = "model")]
                if event.terminal() && !case.2[id].management() {
                    record(TableReleased(event == Committed(Ok(()))));
                }
                record(event);
            }
            Returned(report) if !owner.logs[id].entered => {
                record(Began(Err(if report.conflicts == 0 {
                    Fault::Aborted(0)
                } else {
                    Fault::Conflict(ConflictReason::Begin)
                })));
            }
            _ => {}
        }
    }
    // Enumerate both total orders and both outcomes of an unanswered
    // commit. Non-SPI marks leave that projected prefix unchanged.
    if let Some(prefix) = history::failure(initial.image(), &projected, None) {
        return Err(source[prefix - 1]);
    }
    let end = run.trace.len() + 1;
    if owner.manager.is_some() || owner.probe_due.is_some() {
        return Err(end);
    }
    // Table acquisition is no longer a serialization point. A suspended
    // attempt can observe the new generation and abort before its body.
    for first in 0..2 {
        let mut state = initial;
        if [first, 1 - first]
            .into_iter()
            .all(|i| owner.logs[i].replay(case.2[i], &mut state))
            && run.final_image == state.published()
            && run.final_status == state.status(owner.retiring.is_some())
            && history::ordered(initial.image(), &projected, state.image(), first)
        {
            return Ok(state);
        }
    }
    Err(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::Mode;
    type B = Global<Recorder>;

    fn real<M: Driver>(name: &str, prefix: &str) -> (Case, State, Run) {
        let case = *CASES.iter().find(|c| c.0 == name).unwrap();
        let state = State::new::<Observed<B>, M>(case.1);
        let mut queue = Vec::new();
        let (run, checked) = run::execute::<B, M>(case, prefix, Mode::Explore(&mut queue));
        checked.unwrap();
        let replay = run::execute::<B, M>(case, &run.choices, Mode::Replay);
        assert_eq!(replay.0, run);
        assert_eq!(replay.1, checked);
        (case, state, run)
    }

    #[test]
    fn report_the_earliest_violation_across_both_checks() {
        let (case, state, mut run) = real::<stm::FreeList>("free", "");
        let i = run
            .trace
            .iter()
            .position(|&e| e == (0, Spi(Read(1))))
            .unwrap();
        // The second invocation is already invalid even though the
        // physical checker only rejects the following early drop.
        run.trace.insert(i + 1, (0, Spi(Read(1))));
        run.trace.insert(i + 2, (0, Dropped(4)));
        assert_eq!(validate(case, state, &run), Err(i + 2));
    }

    #[test]
    fn reject_mixed_image_before_an_aborting_reader_returns() {
        let (case, state, mut run) = real::<stm::FreeList>("abort-read", "");
        let slot = state.scheme.base() + 3;
        let i = run
            .trace
            .iter()
            .position(|&e| e == (1, Spi(Read(slot))))
            .unwrap();
        let j = i + run.trace[i..]
            .iter()
            .position(|&e| e == (1, Spi(ReadOut(Ok(0)))))
            .unwrap();
        // Unlike the returned value, a tentative load creates no read.
        let k = run.trace[i..j]
            .iter()
            .position(|&e| e == (1, Spi(Atomic(Step::Candidate(slot, 0)))))
            .unwrap();
        run.trace[i + k].1 = Spi(Atomic(Step::Candidate(slot, 1)));
        validate(case, state, &run).unwrap();
        run.trace[j].1 = Spi(ReadOut(Ok(1)));
        assert_eq!(validate(case, state, &run), Err(j + 1));
    }

    #[test]
    fn reject_duplicate_registration_and_access_after_withdrawal() {
        let (case, state, mut run) = real::<stm::Indexed>("republish-read", "");
        let i = run
            .trace
            .iter()
            .position(|&e| e == (0, Spi(Commit)))
            .unwrap();
        let index = N + state.scheme.width() + 3;
        run.trace
            .splice(i..i, [(0, Spi(Write(index, 2))), (0, Spi(Wrote(Ok(()))))]);
        let commit = run
            .trace
            .iter()
            .position(|&e| e == (0, Spi(Committed(Ok(())))))
            .unwrap();
        assert_eq!(validate(case, state, &run), Err(commit + 1));

        let (case, state, mut run) = real::<stm::Indexed>("withdraw-read", "");
        let i = run
            .trace
            .iter()
            .position(|&e| e == (1, Spi(Began(Ok(())))))
            .unwrap()
            + 1;
        run.trace
            .insert(i, (1, Spi(Atomic(Step::Candidate(index, 0)))));
        assert_eq!(validate(case, state, &run), Err(i + 1));
    }

    #[test]
    fn reject_body_after_a_mismatched_generation_and_release_with_a_pinned_tail() {
        for name in ["read", "republish-read"] {
            let (case, state, mut run) = real::<stm::FreeList>(name, "110");
            let abort = run
                .trace
                .iter()
                .position(|&e| e == (1, Spi(Abort)))
                .unwrap();
            assert!(
                run.trace[..abort].contains(&(1, Spi(ReadOut(Ok(state.table_generation + 1)))))
            );
            assert!(run.trace.contains(&(
                1,
                Returned(Answer::conflict(Inspect(false), ConflictReason::Begin).report())
            )));
            let mut bad = run.clone();
            bad.trace
                .insert(abort, (1, Spi(Read(state.scheme.base() + 4))));
            assert_eq!(validate(case, state, &bad), Err(abort + 1));
            if name == "read" {
                let release = run.trace.iter().position(|&e| e == (0, Released)).unwrap();
                assert_eq!(run.final_status.retiring, state.bytes);
                run.trace[release].1 = Retiring;
                assert_eq!(validate(case, state, &run), Err(release + 1));
            }
        }
    }

    #[test]
    fn reject_early_or_repeated_destruction_and_premature_reuse() {
        let (case, state, run) = real::<stm::HierarchicalBitmap>("reserve", "");
        let mut bad = run.clone();
        bad.trace.insert(2, (0, Dropped(6)));
        assert_eq!(validate(case, state, &bad), Err(3));

        let mut bad = run.clone();
        let start = bad.trace.iter().position(|&e| e == (0, Retiring)).unwrap();
        let Probe(Some(probe)) = &mut bad.trace[start + 1].1 else {
            unreachable!()
        };
        probe.saved[1] = Some(0);
        assert_eq!(validate(case, state, &bad), Err(start + 2));

        let mut bad = run.clone();
        let second = bad
            .trace
            .iter()
            .position(|&e| e == (0, Dropped(7)))
            .unwrap();
        bad.trace[second].1 = Dropped(6);
        assert_eq!(validate(case, state, &bad), Err(second + 1));

        let mut bad = run.clone();
        let last = bad
            .trace
            .iter()
            .position(|&e| e == (0, Dropped(10)))
            .unwrap();
        let Probe(Some(probe)) = &mut bad.trace[last + 1].1 else {
            unreachable!()
        };
        probe.retiring = 0;
        assert_eq!(validate(case, state, &bad), Err(last + 2));

        let prefix = run::interrupt_at_drop(&run).unwrap();
        let (case, state, mut bad) = real::<stm::HierarchicalBitmap>("reserve", &prefix);
        let i = bad
            .trace
            .iter()
            .position(|&e| {
                e == (
                    1,
                    Returned(Answer::Managed(Err(GrowthError::InProgress)).report()),
                )
            })
            .unwrap();
        bad.trace[i].1 = Returned(Answer::Managed(Ok(())).report());
        assert_eq!(validate(case, state, &bad), Err(i + 1));
    }
}
