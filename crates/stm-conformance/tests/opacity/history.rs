//! The worker ID is also the attempt ID (no retries). Check both total
//! orders independently at every prefix. A later response can never repair
//! a prefix for which neither order had a legal completion.

use crate::replay::{Branch, Op, replay};
use stm::Fault;
use stm_backends::model::Step;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    #[cfg(feature = "model")]
    TableAcquired,
    #[cfg(feature = "model")]
    TableReleased(bool),
    Begin,
    Began(Result<(), Fault>),
    Prefetch,
    Prefetched,
    Read(usize),
    ReadOut(Result<u32, Fault>),
    Write(usize, u32),
    Wrote(Result<(), Fault>),
    Branch(Branch),
    Commit,
    Committed(Result<(), Fault>),
    Abort,
    Aborted,
    Atomic(Step),
}
use Event::*;

impl Event {
    pub fn terminal(self) -> bool {
        matches!(self, Began(Err(_)) | Committed(_) | Aborted)
    }
}

#[derive(Default)]
struct Attempt {
    started: bool,
    // None before acquisition (also for fixed stores), true while held,
    // false after release. An attempt can never reacquire the table.
    #[cfg(feature = "model")]
    table: Option<bool>,
    after_other: bool,
    pending: Option<Event>,
    failed: bool,
    committed: Option<bool>,
    operations: Vec<Op>,
}

impl Attempt {
    fn accept(&mut self, event: Event, other_finished: bool, size: usize) -> bool {
        if self.committed.is_some() {
            return false;
        }
        match (self.pending, event) {
            (None, Begin) if !self.started => {
                self.started = true;
                self.after_other = other_finished;
                self.pending = Some(event);
            }
            (None, Prefetch) if self.started && !self.failed => self.pending = Some(event),
            (Some(Prefetch), Atomic(Step::Load(_))) => {}
            #[cfg(feature = "version64")]
            (Some(Prefetch), Atomic(Step::Load64(_))) => {}
            (Some(Prefetch), Prefetched) => self.pending = None,
            (Some(Prefetch), _) => return false,
            (Some(_), Atomic(_)) => {}
            #[cfg(feature = "model")]
            (Some(Begin), TableAcquired) if self.table.is_none() => self.table = Some(true),
            #[cfg(feature = "model")]
            (Some(Begin | Commit | Abort), TableReleased(_)) if self.table == Some(true) => {
                self.table = Some(false)
            }
            (Some(Begin), Began(result)) => {
                self.pending = None;
                if result.is_err() {
                    self.committed = Some(false);
                }
            }
            (None, Read(i) | Write(i, _)) if i >= size => return false,
            (None, Branch(b)) if self.started && !self.failed => {
                self.operations.push(Op::Branch(b));
            }
            (None, Read(_) | Write(_, _) | Commit | Abort)
                if self.started && (!self.failed || event == Abort) =>
            {
                self.pending = Some(event);
            }
            (Some(Read(slot)), ReadOut(result)) => {
                self.pending = None;
                match result {
                    Ok(value) => self.operations.push(Op::Read(slot, value)),
                    Err(_) => self.failed = true,
                }
            }
            (Some(Write(slot, value)), Wrote(result)) => {
                self.pending = None;
                match result {
                    Ok(()) => self.operations.push(Op::Write(slot, value)),
                    Err(_) => self.failed = true,
                }
            }
            (Some(Commit), Committed(result)) => {
                self.pending = None;
                self.committed = Some(result.is_ok());
            }
            (Some(Abort), Aborted) => {
                self.pending = None;
                self.committed = Some(false);
            }
            _ => return false,
        }
        true
    }

    fn execute<const N: usize>(&self, mut cells: [u32; N]) -> Option<[u32; N]> {
        let committing = self.pending == Some(Commit) || self.committed == Some(true);
        replay(&self.operations, &mut cells, committing).then_some(cells)
    }
}

fn possible<const N: usize>(
    attempts: &[Attempt; 2],
    initial: [u32; N],
    expected: Option<[u32; N]>,
    candidates: impl IntoIterator<Item = usize>,
    legal: &impl Fn(usize, &[u32; N], &[u32; N]) -> bool,
) -> bool {
    for i in candidates {
        let first = &attempts[i];
        let second = &attempts[1 - i];
        if first.after_other {
            continue;
        }
        let Some(tentative) = first.execute(initial) else {
            continue;
        };
        // Without a commit invocation, live attempts complete by abort.
        // Pending reads and writes have no response to justify or publish.
        // Only the first transaction can affect another's observations.
        let outcomes: &[bool] = match (first.committed, first.pending) {
            (Some(true), _) => &[true],
            (None, Some(Commit)) => &[false, true],
            _ => &[false],
        };
        for &commit in outcomes {
            if commit && !legal(i, &initial, &tentative) {
                continue;
            }
            let shared = if commit { tentative } else { initial };
            let Some(next) = second.execute(shared) else {
                continue;
            };
            // A final store is supplied only after both terminal responses.
            let result = if second.committed == Some(true) {
                if !legal(1 - i, &shared, &next) {
                    continue;
                }
                next
            } else {
                shared
            };
            if expected.is_none_or(|values| values == result) {
                return true;
            }
        }
    }
    false
}

/// One-based prefix length, with the final store as an optional extra observation.
pub fn failure<const N: usize>(
    initial: [u32; N],
    events: &[(usize, Event)],
    final_store: Option<[u32; N]>,
) -> Option<usize> {
    failure_with(initial, events, final_store, |_, _, _| true)
}

pub fn failure_with<const N: usize>(
    initial: [u32; N],
    events: &[(usize, Event)],
    final_store: Option<[u32; N]>,
    legal: impl Fn(usize, &[u32; N], &[u32; N]) -> bool,
) -> Option<usize> {
    let mut attempts = [Attempt::default(), Attempt::default()];
    for (n, &(id, event)) in events.iter().enumerate() {
        if id > 1 {
            return Some(n + 1);
        }
        let other_finished = attempts[1 - id].committed.is_some();
        if !attempts[id].accept(event, other_finished, N)
            || !possible(&attempts, initial, None, 0..2, &legal)
        {
            return Some(n + 1);
        }
    }
    if final_store.is_some()
        && (attempts.iter().any(|a| a.committed.is_none())
            || !possible(&attempts, initial, final_store, 0..2, &legal))
    {
        return Some(events.len() + 1);
    }
    None
}

/// Require the same serialization for public results and the complete SPI history.
pub fn ordered<const N: usize>(
    initial: [u32; N],
    events: &[(usize, Event)],
    values: [u32; N],
    first: usize,
) -> bool {
    ordered_with(initial, events, values, first, |_, _, _| true)
}

pub fn ordered_with<const N: usize>(
    initial: [u32; N],
    events: &[(usize, Event)],
    values: [u32; N],
    first: usize,
    legal: impl Fn(usize, &[u32; N], &[u32; N]) -> bool,
) -> bool {
    let mut attempts = [Attempt::default(), Attempt::default()];
    for &(id, event) in events {
        if id > 1 {
            return false;
        }
        let other_finished = attempts[1 - id].committed.is_some();
        if !attempts[id].accept(event, other_finished, N) {
            return false;
        }
    }
    first < 2
        && attempts.iter().all(|a| a.committed.is_some())
        && possible(&attempts, initial, Some(values), [first], &legal)
}

const PUBLISH: [(usize, Event); 7] = [
    (0, Begin),
    (0, Began(Ok(()))),
    (0, Write(0, 30)),
    (0, Wrote(Ok(()))),
    (0, Write(1, 70)),
    (0, Wrote(Ok(()))),
    (0, Commit),
];

fn observe(left: u32, right: u32) -> [(usize, Event); 9] {
    [
        (1, Begin),
        (1, Began(Ok(()))),
        (1, Read(0)),
        (1, Atomic(Step::Candidate(0, 99))),
        (1, ReadOut(Ok(left))),
        (1, Read(1)),
        (1, ReadOut(Ok(right))),
        (1, Abort),
        (1, Aborted),
    ]
}

#[test]
fn pending_commit_can_publish_but_may_still_abort() {
    let initial = [60, 40];
    let mut h = PUBLISH.to_vec();
    h.extend(observe(30, 70));
    assert_eq!(failure(initial, &h, None), None);
    h.push((
        0,
        Committed(Err(Fault::Conflict(stm::ConflictReason::Validation))),
    ));
    assert_eq!(failure(initial, &h, None), Some(h.len()));
    h.pop();
    h.push((0, Committed(Ok(()))));
    assert_eq!(failure(initial, &h, Some([30, 70])), None);
    assert!(ordered(initial, &h, [30, 70], 0));
    assert!(!ordered(initial, &h, [30, 70], 1));
    assert_eq!(failure(initial, &h, Some(initial)), Some(h.len() + 1));
    let mut h = PUBLISH.to_vec();
    h.extend(observe(60, 40));
    h.push((
        0,
        Committed(Err(Fault::Conflict(stm::ConflictReason::Validation))),
    ));
    assert_eq!(failure(initial, &h, Some(initial)), None);
}

#[test]
fn mixed_pair_fails_at_second_response_even_when_reader_aborts() {
    let mut h = PUBLISH.to_vec();
    h.extend(observe(60, 70));
    h.push((0, Committed(Ok(()))));
    assert_eq!(failure([60, 40], &h, None), Some(PUBLISH.len() + 7));
}

#[test]
fn real_time_applies_to_aborted_readers_and_failed_commits_do_not_publish() {
    let mut h = PUBLISH.to_vec();
    h.push((0, Committed(Ok(()))));
    h.extend(observe(60, 40));
    assert_eq!(failure([60, 40], &h, None), Some(PUBLISH.len() + 1 + 5));
    let mut h = PUBLISH[..6].to_vec();
    h.extend(observe(30, 70));
    assert_eq!(failure([60, 40], &h, None), Some(6 + 5));
}

#[test]
fn own_last_write_is_visible_until_abort_and_private_afterward() {
    let mut h = PUBLISH[..6].to_vec();
    h.extend([
        (0, Write(0, 11)),
        (0, Wrote(Ok(()))),
        (0, Read(0)),
        (0, ReadOut(Ok(11))),
        (0, Abort),
        (0, Aborted),
    ]);
    h.extend(observe(60, 40));
    assert_eq!(failure([60, 40], &h, Some([60, 40])), None);
    h[9].1 = ReadOut(Ok(30));
    assert_eq!(failure([60, 40], &h, None), Some(10));
}

#[test]
fn or_else_batch_cannot_be_split_even_by_an_aborted_consumer() {
    use crate::replay::Branch::*;
    // The two words are lengths of queues published together.
    let mut h = vec![
        (1, Begin),
        (1, Began(Ok(()))),
        (1, Branch(Enter)),
        (1, Read(0)),
        (1, ReadOut(Ok(0))),
        (1, Branch(Restore)),
        (0, Begin),
        (0, Began(Ok(()))),
        (0, Write(0, 1)),
        (0, Wrote(Ok(()))),
        (0, Write(1, 1)),
        (0, Wrote(Ok(()))),
        (0, Commit),
        (0, Committed(Ok(()))),
        (1, Read(1)),
        (1, ReadOut(Ok(1))),
    ];
    let bad = h.len();
    for end in [[Commit, Committed(Ok(()))], [Abort, Aborted]] {
        h.push((1, Branch(Select)));
        h.extend(end.map(|e| (1, e)));
        assert_eq!(failure([0; 2], &h, Some([1; 2])), Some(bad));
        h.truncate(bad);
    }
    // The same consumer could have seen both queues empty and retried.
    h[bad - 1].1 = ReadOut(Ok(0));
    h.extend([(1, Branch(Restore)), (1, Abort), (1, Aborted)]);
    assert_eq!(failure([0; 2], &h, Some([1; 2])), None);
}

#[test]
fn or_else_restore_discards_overwrites_and_appends_only() {
    use crate::replay::Branch::*;
    let mut h = vec![
        (0, Begin),
        (0, Began(Ok(()))),
        (0, Write(0, 10)),
        (0, Wrote(Ok(()))),
        (0, Branch(Enter)),
        (0, Write(0, 20)),
        (0, Wrote(Ok(()))),
        (0, Write(1, 30)),
        (0, Wrote(Ok(()))),
        (0, Branch(Restore)),
        (0, Read(0)),
        (0, ReadOut(Ok(10))),
        (0, Read(1)),
        (0, ReadOut(Ok(0))),
        (0, Branch(Select)),
        (0, Commit),
        (0, Committed(Ok(()))),
        (1, Begin),
        (1, Began(Ok(()))),
        (1, Branch(Enter)),
        (1, Abort),
        (1, Aborted),
    ];
    assert_eq!(failure([0; 2], &h, Some([10, 0])), None);
    for (i, event) in [
        (11, ReadOut(Ok(20))),
        (13, ReadOut(Ok(30))),
        (14, Commit),
        (19, Branch(Select)),
        (19, Branch(Restore)),
    ] {
        let saved = std::mem::replace(&mut h[i].1, event);
        assert_eq!(failure([0; 2], &h, None), Some(i + 1));
        h[i].1 = saved;
    }
}

#[test]
fn prefetch_allows_only_metadata_loads() {
    let mut trace = [
        (0, Begin),
        (0, Began(Ok(()))),
        (0, Prefetch),
        (0, Atomic(Step::Load(0))),
        (0, Prefetched),
        (0, Abort),
        (0, Aborted),
    ];
    assert_eq!(failure([0], &trace, None), None);
    #[cfg(feature = "version64")]
    {
        trace[3].1 = Atomic(Step::Load64(1 << 32));
        assert_eq!(failure([0], &trace, None), None);
    }
    for step in [
        Step::Candidate(0, 0),
        Step::Store(0),
        Step::Cas(Ok(0)),
        #[cfg(feature = "version64")]
        Step::Store64(0),
        #[cfg(feature = "version64")]
        Step::Cas64(Ok(0)),
    ] {
        trace[3].1 = Atomic(step);
        assert_eq!(failure([0], &trace, None), Some(4));
    }
}
