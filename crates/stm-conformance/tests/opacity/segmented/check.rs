//! Check physical accessibility independently of the logical prefix oracle.
//! The logical image pads unallocated slots with zeros. Those slots are
//! inaccessible until publication, except to the publisher with its private view.
use super::*;
use Event::*;

pub(super) fn table(case: Case, initial: Image, trace: &[(usize, Event)]) -> Option<usize> {
    snapshots(case, initial, trace).err()
}

// Only a successful publication changes the mapping. No scheduled step
// separates installation from the publisher's TableReleased event. A reader
// pinned earlier must validate against its own generation, even after a switch.
fn snapshots(case: Case, initial: Image, trace: &[(usize, Event)]) -> Result<[bool; 2], usize> {
    let mut held = [false; 2];
    let mut released = [None; 2];
    let mut reading = [None; 2];
    let mut inspected = [0; 2];
    let mut current = (initial[4] as usize, initial[13]);
    let mut pinned = [current; 2];
    let mut candidate = None;
    let mut stale = [false; 2];
    let mut verified = [false; 2];
    for (index, &(id, e)) in trace.iter().enumerate() {
        if id > 1 {
            return Err(index + 1);
        }
        let publisher = matches!(case.2[id], Publish(_));
        let ordinary = !publisher && case.0 != "reserve";
        let (k, generation) = pinned[id];
        if matches!(case.2[id], Inspect) {
            let slots: &[usize] = if k == 1 {
                &[13, 4]
            } else {
                &[13, 4, 18, 19, 20, 21]
            };
            match e {
                Read(slot) if slots.get(inspected[id]) == Some(&slot) => inspected[id] += 1,
                Read(_) | Write(..) => return Err(index + 1),
                Commit if inspected[id] != slots.len() => return Err(index + 1),
                _ => {}
            }
        }
        let accessible = |slot: usize| slot < 14 + 4 * (k + usize::from(publisher));
        let valid = match e {
            Begin => !held[id],
            TableAcquired => {
                let available = !held[id] && released[id].is_none();
                held[id] = true;
                pinned[id] = current;
                available
            }
            TableReleased(success) => {
                let ok = held[id];
                held[id] = false;
                released[id] = Some(success);
                if publisher && success {
                    current = (k + 1, candidate.ok_or(index + 1)?);
                }
                ok
            }
            Began(Err(_)) | Committed(_) | Aborted => {
                released[id] == Some(e == Committed(Ok(()))) && !held[id]
            }
            Read(slot) => {
                reading[id] = Some(slot);
                held[id]
                    && accessible(slot)
                    && (!ordinary || verified[id] || (slot == 13 && !stale[id]))
            }
            ReadOut(result) => match (reading[id].take(), result) {
                (Some(13), Ok(value)) if ordinary => {
                    stale[id] = value != generation;
                    verified[id] = !stale[id];
                    held[id]
                }
                (Some(4), Ok(n)) => held[id] && n as usize == k,
                _ => held[id],
            },
            Write(slot, v) => {
                if publisher && slot == 13 {
                    candidate = Some(v);
                }
                held[id] && accessible(slot) && (!ordinary || verified[id])
            }
            Commit => held[id] && (!ordinary || verified[id]),
            Atomic(Step::Candidate(slot, _)) => held[id] && accessible(slot),
            _ => held[id],
        };
        if !valid {
            return Err(index + 1);
        }
    }
    Ok(stale)
}

fn apply(state: &mut State, action: Action) -> Result<Value, SegmentedError> {
    match action {
        User(op) => state.apply(op, 0),
        Inspect => Ok(Value::Word(state.k as u32)),
        Publish(false) => {
            state.publish();
            Ok(Value::Word(0))
        }
        Publish(true) => Err(SegmentedError::Stm(Error::RetryLimit {
            last: ConflictReason::Validation,
        })),
    }
}

fn reports(case: Case, state: &State, r: &Run, first: usize, stale: [bool; 2]) -> Option<State> {
    let mut state = state.clone();
    for id in [first, 1 - first] {
        let mut failure = stale[id].then_some(Fault::Conflict(ConflictReason::Begin));
        let mut success = false;
        let mut count = 0;
        for &(worker, event) in &r.schedule.trace {
            if worker != id {
                continue;
            }
            match event {
                Read(_) | Write(..) => count += 1,
                Began(Err(f)) | ReadOut(Err(f)) | Wrote(Err(f)) | Committed(Err(f)) => {
                    failure = Some(f)
                }
                Committed(Ok(())) => success = true,
                _ => {}
            }
        }
        let bound = match case.2[id] {
            User(Op::Push(_)) => seglist::push::K,
            User(Op::Pop) => seglist::pop::K,
            User(Op::Replace(..)) => seglist::replace_pair::K,
            User(Op::Sum(_)) => seglist::sum::K,
            Publish(_) => 22,
            Inspect => 6,
        };
        let expected = match failure {
            Some(Fault::Conflict(last)) => Err(SegmentedError::Stm(Error::RetryLimit { last })),
            None => apply(&mut state, case.2[id]),
            _ => return None,
        };
        if matches!(case.2[id], Publish(_)) && failure.is_some() {
            // The candidate is issued before the backend begin, including
            // failed starts. Recovery must publish a fresh generation.
            state.next_table_generation += 1;
        }
        let result = &r.results[id];
        if count > bound + u32::from(matches!(case.2[id], User(_)))
            || result.attempts != 1
            || result.conflicts != u32::from(failure.is_some())
            || expected != result.result
            || success != expected.is_ok()
        {
            return None;
        }
    }
    (state.image() == r.final_store).then_some(state)
}

pub(super) fn validate(case: Case, state: &State, r: &Run) -> Result<State, usize> {
    // A successful transition must match a whole abstract operation,
    // including free-list links, counters, budget and both record fields.
    // With two attempts its predecessor is initial or the other commit.
    let transitions = [0, 1].map(|id| {
        [false, true].map(|after_other| {
            let mut s = state.clone();
            if after_other {
                apply(&mut s, case.2[1 - id]).ok()?;
            }
            let from = s.image();
            apply(&mut s, case.2[id]).ok()?;
            Some((from, s.image()))
        })
    });
    let legal = |id: usize, old: &Image, new: &Image| {
        transitions[id]
            .iter()
            .flatten()
            .any(|(from, to)| from == old && to == new)
    };
    let trace = &r.schedule.trace;
    let physical = snapshots(case, r.initial, trace);
    let logical = history::failure_with(r.initial, trace, Some(r.final_store), legal);
    if let Some(n) = physical.err().into_iter().chain(logical).min() {
        return Err(n);
    }
    if covers(&r.final_store) {
        for first in 0..2 {
            if history::ordered_with(r.initial, trace, r.final_store, first, legal)
                && let Some(final_state) = reports(case, state, r, first, physical?)
            {
                return Ok(final_state);
            }
        }
    }
    Err(trace.len() + 2)
}

#[test]
fn reject_unpublished_and_mixed_observations_at_the_first_bad_prefix() {
    let first = cases().into_iter().find(|c| c.0 == "abort-reader").unwrap();
    let mut r = run::<Global<Recorder>>(first, "", None);
    let mut state = State::new::<Observed<Global<Recorder>>>();
    state.apply(Op::Push(record(40)), 0).unwrap();
    state.reserve();
    state.publish();
    state.apply(Op::Push(record(60)), 0).unwrap();
    assert_eq!(validate(first, &state, &r).err(), None);

    // This reader aborts, but cannot return one stale field or a broken link.
    for (slot, bad) in [(15, 40), (20, 60), (21, 6)] {
        let trace = &mut r.schedule.trace;
        let at = trace.iter().position(|&e| e == (1, Read(slot))).unwrap();
        let index = at
            + trace[at..]
                .iter()
                .position(|(_, e)| matches!(e, ReadOut(_)))
                .unwrap();
        let saved = std::mem::replace(&mut trace[index].1, ReadOut(Ok(bad)));
        assert_eq!(validate(first, &state, &r).err(), Some(index + 1));
        r.schedule.trace[index].1 = saved;
    }
    // A field omitted by the writer is invalid even before the first reader.
    let trace = &mut r.schedule.trace;
    let i = trace.iter().position(|&e| e == (0, Write(15, 70))).unwrap();
    trace[i].1 = Write(15, 40);
    let commit = trace
        .iter()
        .position(|&e| e == (0, Committed(Ok(()))))
        .unwrap();
    assert_eq!(validate(first, &state, &r).err(), Some(commit + 1));

    let rollback = cases()
        .into_iter()
        .find(|c| c.0 == "inspect-rollback")
        .unwrap();
    let r = run::<Global<Recorder>>(rollback, "", None);
    let trace = &r.schedule.trace;
    let at = trace.iter().position(|&e| e == (1, Began(Ok(())))).unwrap();
    let mut prefix = trace[..=at].to_vec();
    prefix.push((1, Read(18)));
    assert_eq!(table(rollback, r.initial, &prefix), Some(prefix.len()));
    let overlap = [
        (0, Begin),
        (0, TableAcquired),
        (1, Begin),
        (1, TableAcquired),
    ];
    assert_eq!(table(rollback, r.initial, &overlap), None);
}

#[test]
fn ordinary_attempt_cannot_access_a_rolled_back_segment() {
    // Use the ordinary push, so the inspector's expected read sequence
    // cannot independently reject an otherwise accessible slot.
    let case = cases().into_iter().find(|c| c.0 == "rollback").unwrap();
    let r = run::<Global<Recorder>>(case, "", None);
    let trace = &r.schedule.trace;
    let at = trace.iter().position(|&e| e == (1, Began(Ok(())))).unwrap();
    let mut prefix = trace[..=at].to_vec();
    let tail = trace[at..]
        .iter()
        .position(|&e| e == (1, ReadOut(Ok(0))))
        .unwrap();
    prefix.extend_from_slice(&trace[at + 1..=at + tail]);
    assert!(prefix.contains(&(0, TableReleased(false))));
    assert!(prefix.contains(&(
        0,
        Committed(Err(Fault::Conflict(ConflictReason::Validation)))
    )));
    assert_eq!(table(case, r.initial, &prefix), None);

    for (slot, allowed) in [(17, true), (18, false)] {
        for event in [Read(slot), Write(slot, 0), Atomic(Step::Candidate(slot, 0))] {
            prefix.push((1, event));
            let expected = (!allowed).then_some(prefix.len());
            assert_eq!(table(case, r.initial, &prefix), expected, "{event:?}");
            prefix.pop();
        }
    }
}

#[test]
fn generation_change_between_pin_and_begin_must_abort_before_the_body() {
    let case = cases().into_iter().find(|c| c.0 == "inspect").unwrap();
    let mut state = State::new::<Observed<Global<Recorder>>>();
    state.apply(Op::Push(record(40)), 0).unwrap();
    state.reserve();
    // Pin K=1, publish K=2, then let the pinned reader start its backend.
    let mut r = run::<Global<Recorder>>(case, "110", None);
    validate(case, &state, &r).unwrap();
    assert_eq!(
        r.results[1].result,
        Err(SegmentedError::Stm(Error::RetryLimit {
            last: ConflictReason::Begin,
        }))
    );
    let trace = &mut r.schedule.trace;
    assert_eq!(snapshots(case, r.initial, trace), Ok([false, true]));
    let at = trace
        .iter()
        .position(|&e| e == (1, ReadOut(Ok(1))))
        .unwrap()
        + 1;
    trace.insert(at, (1, Read(4)));
    assert_eq!(table(case, r.initial, trace), Some(at + 1));
}

#[test]
fn reject_uninitialized_value_after_publication() {
    let case = cases().into_iter().find(|c| c.0 == "inspect").unwrap();
    let mut r = run::<Global<Recorder>>(case, "", None);
    let mut state = State::new::<Observed<Global<Recorder>>>();
    state.apply(Op::Push(record(40)), 0).unwrap();
    state.reserve();
    let trace = &mut r.schedule.trace;
    let at = trace.iter().position(|&e| e == (1, Read(19))).unwrap();
    let index = at
        + trace[at..]
            .iter()
            .position(|(_, e)| matches!(e, ReadOut(_)))
            .unwrap();
    trace[index].1 = ReadOut(Ok(1));
    assert_eq!(validate(case, &state, &r).err(), Some(index + 1));
}

#[test]
fn reject_duplicate_table_acquisition_or_missing_inspection() {
    let case = cases().into_iter().find(|c| c.0 == "inspect").unwrap();
    let mut r = run::<Global<Recorder>>(case, "", None);
    let mut state = State::new::<Observed<Global<Recorder>>>();
    state.apply(Op::Push(record(40)), 0).unwrap();
    state.reserve();
    validate(case, &state, &r).unwrap();

    let trace = &mut r.schedule.trace;
    let i = trace.iter().position(|&e| e == (1, TableAcquired)).unwrap() + 1;
    trace.splice(i..i, [(1, TableReleased(false)), (1, TableAcquired)]);
    assert_eq!(table(case, r.initial, trace), Some(i + 2));
    assert_eq!(history::failure(r.initial, trace, None), Some(i + 2));
    assert_eq!(validate(case, &state, &r).unwrap_err(), i + 2);
    let trace = &mut r.schedule.trace;
    trace.drain(i..i + 2);

    let at = trace.iter().position(|&e| e == (1, Read(20))).unwrap();
    let n = trace[at..]
        .iter()
        .position(|(_, e)| matches!(e, ReadOut(_)))
        .unwrap();
    trace.drain(at..=at + n);
    assert_eq!(trace[at], (1, Read(21)));
    assert_eq!(validate(case, &state, &r).unwrap_err(), at + 1);
}

#[test]
fn malformed_published_count_is_reported_without_indexing_the_histogram() {
    let case = cases().into_iter().find(|c| c.0 == "inspect").unwrap();
    let mut r = run::<Global<Recorder>>(case, "", None);
    let mut state = State::new::<Observed<Global<Recorder>>>();
    state.apply(Op::Push(record(40)), 0).unwrap();
    state.reserve();
    let mut observed = [0; 2];
    for k in [0, 3, u32::MAX] {
        r.results[1].result = Ok(Value::Word(k));
        assert_eq!(
            validate(case, &state, &r).unwrap_err(),
            r.schedule.trace.len() + 2
        );
        count_inspect(&mut observed, &r.results[1]);
    }
    assert_eq!(observed, [0, 0]);
}
