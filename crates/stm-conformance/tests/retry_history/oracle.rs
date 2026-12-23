//! One producer attempt and a real-time chain of consumer attempts. Every
//! total order inserts the producer at one cut in this chain.
use super::{Actor, Event, Trace};
use Event::*;

enum Op {
    Read(usize, u32),
    Write(usize, u32),
}

struct Attempt {
    actor: Actor,
    start: usize,
    end: Option<usize>,
    pending: Option<Event>,
    committing: bool,
    committed: bool,
    ops: Vec<Op>,
}

impl Attempt {
    fn accept(&mut self, pos: usize, event: Event) {
        assert!(self.end.is_none());
        match (self.pending.take(), event) {
            (Some(Begin), Began(result)) => {
                if result.is_err() {
                    self.end = Some(pos);
                }
            }
            (None, Read(_) | Write(..) | Abort | Commit) => {
                self.pending = Some(event);
                self.committing = event == Commit;
            }
            (Some(Read(slot)), ReadOut(r)) => {
                if let Ok(v) = r {
                    self.ops.push(Op::Read(slot, v));
                }
            }
            (Some(Write(slot, v)), Wrote(Ok(()))) => self.ops.push(Op::Write(slot, v)),
            (Some(Write(..)), Wrote(Err(_))) => {}
            (Some(Commit), Committed(result)) => {
                self.committed = result.is_ok();
                self.committing = false;
                self.end = Some(pos);
            }
            (Some(Abort), Aborted) => self.end = Some(pos),
            other => panic!("invalid invocation or response {other:?}"),
        }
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
                    for op in &tx.ops {
                        match *op {
                            Op::Read(i, v) if local[i] != v => continue 'completion,
                            Op::Read(..) => {}
                            Op::Write(i, v) => local[i] = v,
                        }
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
            Atomic(_) | Register | Unregister | Status | Wake | Done => continue,
            Begin => {
                assert!(
                    txs.iter()
                        .filter(|tx| tx.actor == actor)
                        .all(|tx| tx.end.is_some() && actor == Actor::Take)
                );
                txs.push(Attempt {
                    actor,
                    start: pos,
                    end: None,
                    pending: Some(Begin),
                    committing: false,
                    committed: false,
                    ops: Vec::new(),
                });
            }
            _ => txs
                .iter_mut()
                .rev()
                .find(|tx| tx.actor == actor)
                .unwrap()
                .accept(pos, event),
        }
        if !legal(&txs, initial, None) {
            return Some(pos + 1);
        }
    }
    assert!(txs.iter().all(|tx| tx.end.is_some()));
    (!legal(&txs, initial, Some(final_words))).then_some(trace.len())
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
