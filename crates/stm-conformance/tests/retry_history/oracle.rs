//! One producer attempt and a real-time chain of consumer attempts. Every
//! total order inserts the producer at one cut in this chain.
use super::{Actor, Event, Trace};
use crate::replay::{Op, replay};
use Event::*;

struct Attempt {
    actor: Actor,
    start: usize,
    end: Option<usize>,
    pending: Option<Event>,
    failed: bool,
    committing: bool,
    committed: bool,
    ops: Vec<Op>,
}

impl Attempt {
    fn accept(&mut self, pos: usize, event: Event) -> bool {
        if self.end.is_some() || self.failed && !matches!(event, Abort | Aborted) {
            return false;
        }
        match (self.pending.take(), event) {
            (Some(Begin), Began(result)) => {
                if result.is_err() {
                    self.end = Some(pos);
                }
            }
            (None, Branch(b)) => self.ops.push(Op::Branch(b)),
            (None, Summary) => {}
            (None, Read(_) | Write(..) | Abort | Commit) => {
                self.pending = Some(event);
                self.committing = event == Commit;
            }
            (Some(Read(slot)), ReadOut(Ok(v))) => self.ops.push(Op::Read(slot, v)),
            (Some(Write(slot, v)), Wrote(Ok(()))) => self.ops.push(Op::Write(slot, v)),
            (Some(Read(_)), ReadOut(Err(_))) | (Some(Write(..)), Wrote(Err(_))) => {
                self.failed = true;
            }
            (Some(Commit), Committed(result)) => {
                self.committed = result.is_ok();
                self.committing = false;
                self.end = Some(pos);
            }
            (Some(Abort), Aborted) => self.end = Some(pos),
            _ => return false,
        }
        true
    }
}

fn legal(attempts: &[Attempt], initial: &[u32], final_words: Option<&[u32]>) -> bool {
    let put = attempts.iter().find(|tx| tx.actor == Actor::Put);
    let mut order: Vec<_> = attempts
        .iter()
        .filter(|tx| tx.actor == Actor::Take)
        .collect();
    let cuts = if put.is_some() { order.len() + 1 } else { 1 };
    for cut in 0..cuts {
        if let Some(producer) = put {
            order.insert(cut, producer);
        }
        let respects_time = order.iter().enumerate().all(|(i, tx)| {
            order[i + 1..]
                .iter()
                .all(|other| other.end.is_none_or(|end| end > tx.start))
        });
        if respects_time {
            // Completing a pending commit may either publish or abort. Other
            // unfinished attempts can only expose their own prior writes.
            let pending = order.iter().filter(|tx| tx.committing).count();
            'completion: for mut bits in 0..1usize << pending {
                let mut shared = initial.to_vec();
                for tx in &order {
                    let mut local = shared.clone();
                    if !replay(&tx.ops, &mut local, tx.committing || tx.committed) {
                        continue 'completion;
                    }
                    if tx.committed || tx.committing && bits & 1 != 0 {
                        shared = local;
                    }
                    if tx.committing {
                        bits >>= 1;
                    }
                }
                if final_words.is_none_or(|words| words == shared) {
                    return true;
                }
            }
        }
        if put.is_some() {
            order.remove(cut);
        }
    }
    false
}

pub(super) fn failure(trace: &Trace, initial: &[u32], final_words: &[u32]) -> Option<usize> {
    let mut txs: Vec<Attempt> = Vec::new();
    for (pos, &(actor, event)) in trace.iter().enumerate() {
        match event {
            // These steps do not change the externally visible history.
            // In particular, tentative candidate loads are not read results.
            Atomic(_) => continue,
            Storage | Register | Unregister | Status | Wake | Done => {
                // The port runs outside attempts, including abort cleanup.
                let last = txs.iter().rev().find(|tx| tx.actor == actor);
                if last.is_some_and(|tx| tx.end.is_none())
                    || event == Register
                        && last.is_none_or(|tx| {
                            tx.failed || tx.end.is_none_or(|end| trace[end].1 != Aborted)
                        })
                {
                    return Some(pos + 1);
                }
                continue;
            }
            Begin => {
                if txs
                    .iter()
                    .any(|tx| tx.actor == actor && (tx.end.is_none() || actor == Actor::Put))
                {
                    return Some(pos + 1);
                }
                txs.push(Attempt {
                    actor,
                    start: pos,
                    end: None,
                    pending: Some(Begin),
                    failed: false,
                    committing: false,
                    committed: false,
                    ops: Vec::new(),
                });
            }
            _ => {
                let last = txs.iter_mut().rev().find(|tx| tx.actor == actor);
                if last.is_none_or(|tx| !tx.accept(pos, event)) {
                    return Some(pos + 1);
                }
            }
        }
        if !legal(&txs, initial, None) {
            return Some(pos + 1);
        }
    }
    assert!(txs.iter().all(|tx| tx.end.is_some()));
    (!legal(&txs, initial, Some(final_words))).then_some(trace.len())
}

// Both programs commit writes. Every non-conflict abort is a retry
// with a shared read. Check each attempt, including those that fail commit.
pub(super) fn valid_summaries(trace: &Trace, selective: bool) -> bool {
    for actor in [Actor::Take, Actor::Put] {
        let mut failed = false;
        let mut summary = false;
        for &(_, event) in trace.iter().filter(|(a, _)| *a == actor) {
            match event {
                Commit | Abort => {
                    if summary != (selective && !failed) {
                        return false;
                    }
                    summary = false;
                }
                _ if summary => return false,
                Summary => summary = true,
                Begin => failed = false,
                ReadOut(Err(_)) | Wrote(Err(_)) => failed = true,
                _ => {}
            }
        }
        if summary {
            return false;
        }
    }
    true
}

#[test]
fn summary_belongs_to_the_live_attempt_but_storage_access_must_follow_it() {
    use Actor::Take;
    let mut trace = vec![
        (Take, Begin),
        (Take, Began(Ok(()))),
        (Take, Read(0)),
        (Take, ReadOut(Ok(0))),
        (Take, Summary),
        (Take, Abort),
        (Take, Aborted),
        (Take, Storage),
    ];
    assert_eq!(failure(&trace, &[0], &[0]), None);
    assert!(valid_summaries(&trace, true));
    assert!(!valid_summaries(&trace, false));
    trace.remove(4);
    assert!(!valid_summaries(&trace, true));
    assert!(valid_summaries(&trace, false));
    trace.insert(4, (Take, Storage));
    assert_eq!(failure(&trace, &[0], &[0]), Some(5));
}

#[test]
fn a_request_started_after_notification_must_see_the_committed_word() {
    use Actor::*;
    let trace = vec![
        (Put, Begin),
        (Put, Began(Ok(()))),
        (Put, Write(0, 1)),
        (Put, Wrote(Ok(()))),
        (Put, Commit),
        (Put, Committed(Ok(()))),
        (Put, Wake),
        (Take, Begin),
        (Take, Began(Ok(()))),
        (Take, Read(0)),
        (Take, ReadOut(Ok(0))),
        (Take, Abort),
        (Take, Aborted),
    ];
    assert_eq!(failure(&trace, &[0], &[1]), Some(11));
}

#[test]
fn pending_commit_can_publish_but_no_aborted_reader_can_mix_images() {
    use Actor::*;
    let mut trace = vec![
        (Put, Begin),
        (Put, Began(Ok(()))),
        (Put, Write(0, 1)),
        (Put, Wrote(Ok(()))),
        (Put, Write(1, 42)),
        (Put, Wrote(Ok(()))),
        (Put, Commit),
        (Take, Begin),
        (Take, Began(Ok(()))),
        (Take, Read(0)),
        (Take, ReadOut(Ok(1))),
        (Take, Read(1)),
        (Take, ReadOut(Ok(42))),
        (Take, Abort),
        (Take, Aborted),
        (Put, Committed(Ok(()))),
    ];
    assert_eq!(failure(&trace, &[0, 0], &[1, 42]), None);
    trace[12].1 = ReadOut(Ok(0));
    assert_eq!(failure(&trace, &[0, 0], &[1, 42]), Some(13));
}

/// The serial checker can only validate *recorded* reads. Independently
/// require the queue length that caused each retry or successful selection.
/// Both layouts have marker at 0 and three-word queue headers at 1 and 4.
pub(super) fn valid_choices(trace: &Trace, expect_left: bool) -> bool {
    use crate::replay::Branch::*;
    #[derive(Clone, Copy, PartialEq)]
    enum Phase {
        Body,
        Fault,
        Retry,
        Aborting { retry: bool },
        AbortedRetry,
    }
    use Phase::*;
    let mut header = None;
    let mut slot = None;
    let mut length = None;
    let mut selected = false;
    let mut phase = Body;
    for &(actor, event) in trace {
        if actor != Actor::Take || matches!(event, Atomic(_) | Summary) {
            continue;
        }
        // After an operation fault or the second restore, only abort
        // cleanup is legal. Only a completed retry can arm a waiter.
        match (phase, event) {
            (Fault | Retry, Abort) => {
                phase = Aborting {
                    retry: phase == Retry,
                };
                continue;
            }
            (Aborting { retry }, Aborted) => {
                phase = if retry { AbortedRetry } else { Body };
                continue;
            }
            (Fault | Retry | Aborting { .. }, _) => return false,
            (AbortedRetry, Register) => {
                phase = Body;
                continue;
            }
            (_, Abort | Aborted | Register) => return false,
            _ => {}
        }
        match event {
            Begin => {
                phase = Body;
                header = None;
                length = None;
                selected = false;
            }
            Branch(Enter) => {
                header = Some(1);
                length = None;
            }
            Read(i) => slot = Some(i),
            ReadOut(Err(_)) | Wrote(Err(_)) => phase = Fault,
            ReadOut(Ok(n)) if slot == header && header.is_some() => {
                length.get_or_insert(n);
            }
            Branch(Restore) => {
                if length.take() != Some(0) {
                    return false;
                }
                if header == Some(4) {
                    phase = Retry;
                    header = None;
                } else {
                    header = Some(4);
                }
            }
            Branch(Select) => {
                if length.take() != Some(1) || (header == Some(1)) != expect_left {
                    return false;
                }
                header = None;
                selected = true;
            }
            Commit if !selected => return false,
            _ => {}
        }
    }
    matches!(phase, Body | AbortedRetry)
}

#[test]
fn or_else_wake_starts_another_attempt_and_rechecks_the_left_queue() {
    use crate::replay::Branch::*;
    use Actor::*;
    use stm::{ConflictReason, Fault};
    use stm_backends::model::Step;
    let mut trace = vec![
        (Take, Begin),
        (Take, Began(Ok(()))),
        (Take, Branch(Enter)),
        (Take, Read(1)),
        (Take, ReadOut(Ok(0))),
        (Take, Branch(Restore)),
        (Take, Read(4)),
        (Take, ReadOut(Ok(0))),
        (Take, Branch(Restore)),
        (Take, Abort),
        (Take, Aborted),
        (Take, Register),
        (Put, Begin),
        (Put, Began(Ok(()))),
        (Put, Write(4, 1)),
        (Put, Wrote(Ok(()))),
        (Put, Commit),
        (Put, Committed(Ok(()))),
        (Put, Wake),
        (Take, Begin),
        (Take, Began(Ok(()))),
        (Take, Branch(Enter)),
        (Take, Read(1)),
        (Take, ReadOut(Ok(0))),
        (Take, Branch(Restore)),
        (Take, Read(4)),
        (Take, ReadOut(Ok(1))),
        (Take, Branch(Select)),
        (Take, Commit),
        (Take, Committed(Ok(()))),
    ];
    let final_words = [0, 0, 0, 0, 1];
    assert_eq!(failure(&trace, &[0; 5], &final_words), None);
    assert!(valid_choices(&trace, false));
    let mut missing_restore = trace.clone();
    missing_restore.remove(8);
    assert!(!valid_choices(&missing_restore, false));
    for pos in [9, 10] {
        let mut early = trace.clone();
        let register = early.remove(11);
        early.insert(pos, register);
        assert!(!valid_choices(&early, false));
        assert_eq!(failure(&early, &[0; 5], &final_words), Some(pos + 1));
    }
    for (call, response) in [
        (Read(0), ReadOut(Err(Fault::Conflict(ConflictReason::Read)))),
        (
            Write(0, 1),
            Wrote(Err(Fault::Conflict(ConflictReason::WriteLock))),
        ),
    ] {
        // Try to continue at restore, selection or commit after the fault.
        for pos in [5, 27, 28] {
            let mut bad = trace.clone();
            bad.splice(pos..pos, [(Take, call), (Take, response)]);
            assert!(!valid_choices(&bad, false));
            assert_eq!(failure(&bad, &[0; 5], &final_words), Some(pos + 3));
        }
        let mut cleanup = trace[..5].to_vec();
        cleanup.extend([
            (Take, call),
            (Take, response),
            (Take, Abort),
            (Take, Atomic(Step::Store(0))),
            (Take, Aborted),
        ]);
        assert!(valid_choices(&cleanup, false));
        assert_eq!(failure(&cleanup, &[0; 5], &[0; 5]), None);
        cleanup.push((Take, Register));
        assert!(!valid_choices(&cleanup, false));
        assert_eq!(failure(&cleanup, &[0; 5], &[0; 5]), Some(cleanup.len()));
    }
    trace[26].1 = ReadOut(Ok(0));
    assert_eq!(failure(&trace, &[0; 5], &final_words), Some(27));
    trace[26].1 = ReadOut(Ok(1));
    // Removing an observation hides a consistency constraint from serial
    // replay. The independent check must still reject the missing left read.
    trace.drain(22..24);
    assert_eq!(failure(&trace, &[0; 5], &final_words), None);
    assert!(!valid_choices(&trace, false));
}
