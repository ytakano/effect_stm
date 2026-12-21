//! Check the real owner protocol and the SPI histories separately. Every
//! pair contains an exclusive operation, so admission order is a witness
//! for successful STM transitions even if API responses are reordered.
use super::*;
use Event::*;
use Mark::*;

#[derive(Clone, Copy, Default)]
struct AttemptLog {
    started: bool,
    entered: bool,
    terminal: Option<Answer>,
    released: bool,
    done: bool,
    drops: usize,
    inspected: usize,
    read: Option<usize>,
    write: Option<(usize, u32)>,
    fault: Option<Fault>,
    touched: [bool; MAX],
    writes: [Option<u32>; MAX],
}

impl AttemptLog {
    fn spi(
        &mut self,
        action: Action,
        event: Event,
        state: &mut State,
        last_written: &mut [bool; MAX],
    ) -> bool {
        let visible =
            state.len() + usize::from(matches!(action, Publish(_))) * state.scheme.width();
        let inspecting = matches!(action, Inspect(_));
        if self.terminal.is_some() {
            return false;
        }
        match event {
            Atomic(Step::Candidate(slot, _)) => return slot < visible,
            Atomic(_) | Began(Ok(())) | Abort => {}
            Read(slot) if slot < visible => {
                if inspecting {
                    let expected = if self.inspected == 0 {
                        state.scheme.base() + 4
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
                if state.deferred && last_written[slot] && self.writes[slot].is_none() {
                    self.fault = Some(Fault::Conflict(ConflictReason::Read));
                    return result == Err(self.fault.unwrap());
                }
                return result == Ok(self.writes[slot].unwrap_or_else(|| state.image()[slot]));
            }
            Write(slot, value) if slot < visible && !inspecting => {
                self.write = Some((slot, value));
            }
            Wrote(result) => {
                let Some((slot, value)) = self.write.take() else {
                    return false;
                };
                if action == TrimWriteFault && slot == state.scheme.metadata() {
                    self.fault = Some(Fault::WriteFull);
                    return result == Err(Fault::WriteFull);
                }
                self.touched[slot] = true;
                self.writes[slot] = Some(value);
                return result.is_ok();
            }
            Commit => {
                return self.fault.is_none() && !matches!(action, Pop(true) | Inspect(true));
            }
            Committed(_) | Aborted => {
                if inspecting && self.fault.is_none() && self.inspected != visible + 1 {
                    return false;
                }
                let mut next = *state;
                let expected = match self.fault {
                    Some(Fault::Conflict(reason)) => Answer::conflict(action, reason),
                    Some(Fault::WriteFull) if action == TrimWriteFault => next.apply(action),
                    None if action != TrimWriteFault => next.apply(action),
                    _ => return false,
                };
                self.terminal = Some(expected);
                if matches!(action, TrimCommitFault | Publish(true)) {
                    return event == Committed(Err(Fault::Conflict(ConflictReason::Validation)))
                        && self.touched[state.scheme.base() + 4];
                }
                if !expected.success() {
                    return event == Aborted
                        && (action != Pop(true) || self.touched[state.scheme.base() + 3]);
                }
                let mut words = state.image();
                for (word, written) in words.iter_mut().zip(self.writes) {
                    if let Some(value) = written {
                        *word = value;
                    }
                }
                if event != Committed(Ok(())) || words != next.image() {
                    return false;
                }
                if state.k > next.k {
                    let b = state.scheme.base();
                    if ![b + 3, b + 4, b + 7, b + 8, state.scheme.metadata()]
                        .iter()
                        .all(|&i| self.touched[i])
                    {
                        return false;
                    }
                }
                *last_written = self.touched;
                *state = next;
            }
            _ => return false,
        }
        true
    }
}

struct Owner {
    case: Case,
    state: State,
    logs: [AttemptLog; 2],
    holder: Option<usize>,
    retiring: Option<usize>,
    last_written: [bool; MAX],
    probe_due: Option<usize>,
}

impl Owner {
    fn accept(&mut self, id: usize, mark: Mark) -> bool {
        let action = self.case.2[id];
        let log = &mut self.logs[id];
        let width = self.state.scheme.width();
        if let Some(expected_id) = self.probe_due.take() {
            let exclusive = self.holder.is_some_and(|i| self.case.2[i].exclusive());
            let status = (!exclusive).then(|| self.state.status(self.retiring.is_some()));
            return id == expected_id && mark == Probe(status);
        }
        if mark == Invoke && !log.started {
            log.started = true;
            return true;
        }
        if !log.started || log.done {
            return false;
        }
        match mark {
            Acquired(tags) => {
                if self.holder.is_some()
                    || log.entered
                    || self.retiring.is_some() && action.management()
                    || action == Cancel && log.drops != width
                    || tags != self.state.tags(matches!(action, Publish(_)))
                {
                    return false;
                }
                self.holder = Some(id);
                log.entered = true;
            }
            Spi(event) => {
                if self.holder != Some(id)
                    || !log.spi(action, event, &mut self.state, &mut self.last_written)
                {
                    return false;
                }
                if event.terminal() {
                    self.probe_due = Some(id);
                    if !action.management() {
                        self.holder = None;
                        log.released = true;
                    }
                }
            }
            Retiring => {
                if !matches!(
                    log.terminal,
                    Some(Answer::Trimmed(Ok(TrimOutcome::Removed { .. })))
                ) || self.holder != Some(id)
                    || self.retiring.is_some()
                    || self.state.reserved
                {
                    return false;
                }
                self.holder = None;
                self.retiring = Some(id);
                self.probe_due = Some(id);
            }
            Dropped(tag) => {
                if log.drops >= width {
                    return false;
                }
                let start = if action == Cancel && !log.entered && self.state.reserved {
                    2 * width
                } else if self.retiring == Some(id) {
                    // A removal immediately after republication drops
                    // the replacement, never the original allocation.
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
                if self.retiring == Some(id) {
                    if log.drops != width {
                        return false;
                    }
                    self.retiring = None;
                } else {
                    if self.holder != Some(id)
                        || matches!(
                            log.terminal,
                            Some(Answer::Trimmed(Ok(TrimOutcome::Removed { .. })))
                        )
                    {
                        return false;
                    }
                    self.holder = None;
                }
                log.released = true;
                self.probe_due = Some(id);
            }
            Returned(report) => {
                let answer = if let Some(answer) = log.terminal {
                    if !log.released {
                        return false;
                    }
                    answer
                } else if log.entered || action == Cancel && log.drops != width {
                    return false;
                } else if self.holder.is_some() {
                    Answer::conflict(action, ConflictReason::Begin)
                } else if self.retiring.is_some() && action.trim() {
                    Answer::Trimmed(Err(GrowthError::InProgress))
                } else if self.retiring.is_some() && action == Reserve {
                    Answer::Managed(Err(GrowthError::InProgress))
                } else {
                    return false;
                };
                log.done = true;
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
        state: initial,
        logs: [AttemptLog::default(); 2],
        holder: None,
        retiring: None,
        last_written: [false; MAX],
        probe_due: None,
    };
    let mut projected = Vec::new();
    let mut source = Vec::new();
    let mut first = None;
    for (index, &(id, mark)) in run.trace.iter().enumerate() {
        if id >= 2 || !owner.accept(id, mark) {
            // An earlier SPI violation may precede this owner failure.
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
            Acquired(_) => {
                first.get_or_insert(id);
                #[cfg(feature = "model")]
                record(TableAcquired);
            }
            Spi(event) => {
                #[cfg(feature = "model")]
                if event.terminal() && !case.2[id].management() {
                    record(TableReleased(event == Committed(Ok(()))));
                }
                record(event);
            }
            Returned(report) if !owner.logs[id].entered => {
                first.get_or_insert(id);
                // The reason and attempt counts are checked above. In
                // the SPI projection neither rejection exposes a value.
                record(Began(Err(if report.conflicts == 0 {
                    Fault::Aborted(0)
                } else {
                    Fault::Conflict(ConflictReason::Begin)
                })));
            }
            _ => {}
        }
    }
    let end = run.trace.len() + 1;
    let after = owner.state.image();
    // Enumerate both total orders and both outcomes of an unanswered
    // commit. Non-SPI marks leave that projected prefix unchanged.
    if let Some(prefix) = history::failure(initial.image(), &projected, Some(after)) {
        return Err(source.get(prefix - 1).copied().unwrap_or(end));
    }
    if owner.holder.is_some()
        || owner.retiring.is_some()
        || owner.probe_due.is_some()
        || !owner.logs.iter().all(|l| l.done)
        || !history::ordered(initial.image(), &projected, after, first.ok_or(end)?)
        || run.final_image != owner.state.published()
        || run.final_status != owner.state.status(false)
    {
        return Err(end);
    }
    Ok(owner.state)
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
