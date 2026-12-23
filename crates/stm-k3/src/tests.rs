//! Scripted adapter outcomes exercise the coordinator independently of a backend.
use super::*;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{atomic::AtomicU32, mpsc},
    time::Duration,
};
use stm::ConflictReason;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Op {
    Read,
    Add(usize, u32),
    Exhaust(u32),
    Reject,
    Pause(usize),
    Panic,
}

#[derive(Default)]
struct Context {
    calls: Vec<(Op, Policy)>,
    conflict: bool,
    control: Option<(mpsc::Sender<usize>, mpsc::Receiver<()>)>,
}

#[derive(Default)]
struct Store(AtomicU32);

fn exhausted(attempts: u32, last: ConflictReason) -> Report<u32> {
    Report {
        result: Err(Error::RetryLimit { last }),
        attempts,
        conflicts: attempts,
    }
}

fn policy(attempts: u32) -> Policy {
    Policy::max_attempts(attempts).unwrap()
}

impl Adapter for Store {
    type Request = Op;
    type Output = u32;
    type Context = Context;

    fn key(&self, request: Op) -> Option<usize> {
        match request {
            Op::Read => None,
            Op::Add(key, _) => Some(key),
            _ => Some(0),
        }
    }

    fn run(&self, cx: &mut Context, request: Op, budget: Policy) -> Report<u32> {
        cx.calls.push((request, budget));
        if std::mem::take(&mut cx.conflict) {
            assert_eq!(budget, policy(1));
            return exhausted(1, ConflictReason::Begin);
        }
        let result = match request {
            Op::Read => Ok(self.0.load(SeqCst)),
            Op::Add(_, amount) => Ok(self.0.fetch_add(amount, SeqCst) + amount),
            Op::Exhaust(n) => {
                assert_eq!(budget, policy(n));
                return exhausted(n, ConflictReason::Validation);
            }
            Op::Reject => Err(Error::Aborted(2)),
            Op::Pause(i) => {
                let (paused, resume) = cx.control.as_ref().unwrap();
                paused.send(i).unwrap();
                resume.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(self.0.load(SeqCst))
            }
            Op::Panic => panic!("injected adapter failure"),
        };
        Report {
            result,
            attempts: 1,
            conflicts: 0,
        }
    }
}

fn group(workers: usize, limit: u32) -> K3<Store> {
    K3::new(Store::default(), workers, 2, limit).unwrap()
}

#[test]
fn construction_and_unique_worker_lifetimes() {
    for (workers, keys, limit, error) in [
        (0, 1, 1, ConfigError::Workers),
        (19, 1, 1, ConfigError::Workers),
        (1, 0, 1, ConfigError::Keys),
        (1, 1, 0, ConfigError::Attempts),
        (1, usize::MAX, 1, ConfigError::Capacity),
    ] {
        assert_eq!(
            K3::new(Store::default(), workers, keys, limit).err(),
            Some(error)
        );
    }
    let k3 = group(18, 1);
    let handle = k3.worker(17).unwrap();
    assert_eq!(handle.id(), 17);
    assert!(k3.worker(18).is_none());
    assert!(k3.worker(17).is_none());
    drop(handle);
    assert!(k3.worker(17).is_some());
}

#[test]
fn direct_paths_and_terminal_failures_never_recruit() {
    for (op, active, limit, result) in [
        (Op::Read, true, 8, Ok(0)),
        (Op::Add(0, 7), false, 8, Ok(7)),
        (Op::Add(2, 9), true, 8, Ok(9)),
        (Op::Add(1, 2), true, 1, Ok(2)),
        (Op::Add(1, 2), true, 8, Ok(2)),
        (Op::Reject, true, 8, Err(Error::Aborted(2))),
    ] {
        let k3 = group(1, limit);
        let mut cx = Context::default();
        let mut w = k3.worker(0).unwrap();
        let (receipt, role) = w.run(&mut cx, op, active);
        assert_eq!(role, Role::Solo);
        assert_eq!(receipt.result, result);
        assert_eq!((receipt.attempts, receipt.conflicts), (1, 0));
        assert_eq!(
            cx.calls,
            [(
                op,
                policy(if !active || matches!(op, Op::Read | Op::Add(2, _)) {
                    limit
                } else {
                    1
                })
            )]
        );
        assert!(k3.lanes.iter().all(|lane| lane.0.load(SeqCst) == 0));
        let (next, _) = w.run(&mut cx, Op::Add(1, 1), true);
        assert_eq!(next.result, Ok(result.unwrap_or(0) + 1));
    }
}

#[test]
fn solo_exhaustion_counts_the_first_conflict_and_preserves_the_last_reason() {
    for limit in [2, 3, 8, 16, u32::MAX] {
        let k3 = group(1, limit);
        let mut w = k3.worker(0).unwrap();
        let mut cx = Context {
            conflict: true,
            ..Context::default()
        };
        let request = Op::Exhaust(limit - 1);
        let (report, role) = w.run(&mut cx, request, true);
        assert_eq!(role, Role::Solo);
        assert_eq!(report, exhausted(limit, ConflictReason::Validation));
        assert_eq!(
            cx.calls,
            [(request, policy(1)), (request, policy(limit - 1))]
        );
        cx.conflict = true;
        let (next, _) = w.run(&mut cx, Op::Add(0, 4), true);
        assert_eq!((next.result, next.attempts, next.conflicts), (Ok(4), 2, 1));
    }
}

#[test]
fn full_group_preserves_order_payload_and_independent_results() {
    let k3 = group(18, u32::MAX);
    let lane = &k3.lanes[0].0;
    let mut cx = Context::default();
    let ids = [17, 4, 12, 1, 0, 11, 7, 3];
    let calls = [
        (Op::Add(0, 1), Ok(1)),
        (Op::Add(0, 4), Ok(5)),
        (Op::Reject, Err(Error::Aborted(2))),
        (Op::Add(0, 8), Ok(13)),
        (
            Op::Exhaust(u32::MAX - 1),
            Err(Error::RetryLimit {
                last: ConflictReason::Validation,
            }),
        ),
        (Op::Add(0, 16), Ok(29)),
        (Op::Add(0, 32), Ok(61)),
        (Op::Add(0, 64), Ok(125)),
    ];
    let staged: Vec<_> = ids
        .into_iter()
        .zip(calls)
        .map(|(id, (op, result))| {
            let w = k3.worker(id).unwrap();
            let admission = w.admit(lane, op);
            (w, admission, op, result)
        })
        .collect();
    let extra = k3.worker(5).unwrap();
    assert!(matches!(
        extra.admit(lane, Op::Add(0, 128)),
        Admission::Solo
    ));
    assert!(matches!(
        extra.admit(&k3.lanes[1].0, Op::Add(1, 1)),
        Admission::Leader
    ));
    for (index, (w, admission, op, expected)) in staged.into_iter().enumerate() {
        let (receipt, role) = w.finish(&mut cx, op, lane, admission);
        assert_eq!(receipt.result, expected);
        if index == 4 {
            assert_eq!(receipt, exhausted(u32::MAX, ConflictReason::Validation));
        } else {
            assert_eq!((receipt.attempts, receipt.conflicts), (2, 1));
        }
        match role {
            Role::Leader(turns) if index == 0 => {
                let batches: Vec<_> = turns.batches().collect();
                assert_eq!(batches.len(), 1);
                assert!(batches[0].ids().eq(ids));
            }
            Role::Member(prefix) => assert!(prefix.ids().eq(ids[..=index].iter().copied())),
            _ => panic!("unexpected role"),
        }
    }
    assert_eq!(cx.calls, calls.map(|(op, _)| (op, policy(u32::MAX - 1))));
    assert_eq!(lane.load(SeqCst), 0);
    assert_eq!(k3.adapter.0.load(SeqCst), 125);
}

#[test]
fn delayed_append_can_join_an_identical_later_recruitment() {
    let k3 = group(3, 2);
    let lane = &k3.lanes[0].0;
    let mut cx = Context::default();
    let leader = k3.worker(0).unwrap();
    let peer = k3.worker(1).unwrap();
    let late = k3.worker(2).unwrap();
    let op = Op::Add(0, 1);
    let first = leader.admit(lane, op);
    let joined = peer.admit(lane, op);
    let old = Batch(lane.load(SeqCst));
    assert_eq!(leader.finish(&mut cx, op, lane, first).0.result, Ok(1));
    assert_eq!(peer.finish(&mut cx, op, lane, joined).0.result, Ok(2));
    assert_eq!(lane.load(SeqCst), 0);
    let second = leader.admit(lane, op);
    let joined = peer.admit(lane, op);
    let delayed = late.append(lane, old, Op::Add(0, 10));
    assert!(matches!(delayed, Admission::Member(prefix) if prefix.ids().eq([0,1,2])));
    assert_eq!(leader.finish(&mut cx, op, lane, second).0.result, Ok(3));
    assert_eq!(peer.finish(&mut cx, op, lane, joined).0.result, Ok(4));
    assert_eq!(
        late.finish(&mut cx, Op::Add(0, 10), lane, delayed).0.result,
        Ok(14)
    );
    assert_eq!(k3.adapter.0.load(SeqCst), 14);
}

#[test]
fn empty_observation_does_not_drop_a_racing_append_and_loser_runs_solo() {
    let k3 = group(3, 3);
    let lane = &k3.lanes[0].0;
    let mut cx = Context::default();
    let leader = k3.worker(0).unwrap();
    let winner = k3.worker(1).unwrap();
    let loser = k3.worker(2).unwrap();
    let op = Op::Add(0, 2);
    assert!(matches!(leader.admit(lane, op), Admission::Leader));
    let mut recruitment = Recruitment {
        lane,
        owner: Batch::start(0),
        remaining: MAX_TURNS,
    };
    let observed = Batch(lane.load(SeqCst));
    let joined = winner.admit(lane, op);
    let lost = loser.append(lane, observed, Op::Add(0, 10));
    assert!(matches!(lost, Admission::Solo));
    assert!(k3.slots[2].message.try_lock().unwrap().is_none());
    let final_batch = recruitment.take(observed).unwrap();
    assert!(final_batch.ids().eq([0, 1]));
    assert_eq!(lane.load(SeqCst), 0);
    assert!(recruitment.next().is_none());
    let slot = &k3.slots[1];
    slot.send(k3.adapter.run(&mut cx, slot.take_request(), policy(2)));
    assert_eq!(winner.finish(&mut cx, op, lane, joined).0.result, Ok(2));
    let (result, role) = loser.finish(&mut cx, Op::Add(0, 10), lane, lost);
    assert_eq!((result.result, role), (Ok(12), Role::Solo));
    assert_eq!((result.attempts, result.conflicts), (2, 1));
}

#[test]
fn three_turns_allow_rejoining_and_close_before_serving_the_last_batch() {
    let k3 = group(4, 8);
    let lane = &k3.lanes[0].0;
    let leader = k3.worker(0).unwrap();
    let peer = k3.worker(1).unwrap();
    let second = k3.worker(2).unwrap();
    let third = k3.worker(3).unwrap();
    let lead = leader.admit(lane, Op::Pause(0));
    let first = peer.admit(lane, Op::Add(0, 2));
    let (pause_tx, pause_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let wait = |i| assert_eq!(pause_rx.recv_timeout(Duration::from_secs(5)).unwrap(), i);
    thread::scope(|scope| {
        let handle = scope.spawn(move || {
            let mut cx = Context {
                control: Some((pause_tx, resume_rx)),
                ..Context::default()
            };
            leader.finish(&mut cx, Op::Pause(0), lane, lead)
        });
        let mut cx = Context::default();
        wait(0);
        let next = second.admit(lane, Op::Pause(1));
        resume_tx.send(()).unwrap();
        wait(1);
        assert_eq!(
            peer.finish(&mut cx, Op::Add(0, 2), lane, first).0.result,
            Ok(2)
        );
        let again = peer.admit(lane, Op::Add(0, 3));
        let last = third.admit(lane, Op::Pause(2));
        resume_tx.send(()).unwrap();
        wait(2);
        assert_eq!(lane.load(SeqCst), 0);
        resume_tx.send(()).unwrap();
        let (own, role) = handle.join().unwrap();
        assert_eq!(own.result, Ok(0));
        let Role::Leader(turns) = role else {
            panic!("expected leader")
        };
        let batches: Vec<_> = turns
            .batches()
            .map(|b| b.ids().collect::<Vec<_>>())
            .collect();
        assert_eq!(batches, [vec![0, 1], vec![0, 2], vec![0, 1, 3]]);
        assert_eq!(
            second.finish(&mut cx, Op::Pause(1), lane, next).0.result,
            Ok(2)
        );
        assert_eq!(
            peer.finish(&mut cx, Op::Add(0, 3), lane, again).0.result,
            Ok(5)
        );
        assert_eq!(
            third.finish(&mut cx, Op::Pause(2), lane, last).0.result,
            Ok(5)
        );
    });
}

#[test]
fn poison_blocks_new_calls_and_unanswered_followers_never_resubmit() {
    let k3 = group(5, 4);
    let lane = &k3.lanes[0].0;
    let leader = k3.worker(0).unwrap();
    let mut cx = Context::default();
    let op = Op::Add(0, 1);
    let lead = leader.admit(lane, op);
    let peers: Vec<_> = [op, Op::Panic, op]
        .into_iter()
        .enumerate()
        .map(|(i, op)| {
            let w = k3.worker(i + 1).unwrap();
            let joined = w.admit(lane, op);
            (w, op, joined)
        })
        .collect();
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _guard = PanicFlag::new(&k3.failed);
            leader.finish(&mut cx, op, lane, lead)
        }))
        .is_err()
    );
    assert!(k3.failed.load(SeqCst));
    for (i, (w, request, joined)) in peers.into_iter().enumerate() {
        let reply = catch_unwind(AssertUnwindSafe(|| {
            w.finish(&mut cx, request, lane, joined)
        }));
        if i == 0 {
            assert_eq!(reply.unwrap().0.result, Ok(2));
        } else {
            assert!(reply.is_err());
        }
    }
    drop(leader);
    assert!(k3.worker(0).is_none());
    assert!(k3.worker(4).is_none());
    assert_eq!(k3.into_adapter().0.into_inner(), 2);
}

#[test]
fn successful_call_during_unrelated_unwind_leaves_group_usable() {
    struct OnDrop<'a>(Worker<'a, Store>, Context);

    impl Drop for OnDrop<'_> {
        fn drop(&mut self) {
            let _ = self.0.run(&mut self.1, Op::Add(0, 2), true);
        }
    }

    let k3 = group(1, 2);
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _on_drop = OnDrop(k3.worker(0).unwrap(), Context::default());
            panic!("unrelated panic");
        }))
        .is_err()
    );
    let mut worker = k3.worker(0).unwrap();
    let (report, _) = worker.run(&mut Context::default(), Op::Read, false);
    assert_eq!(report.result, Ok(2));
}

#[test]
fn public_panic_disables_existing_handles() {
    let k3 = group(2, 2);
    let mut first = k3.worker(0).unwrap();
    let mut second = k3.worker(1).unwrap();
    let mut cx = Context::default();
    assert!(catch_unwind(AssertUnwindSafe(|| first.run(&mut cx, Op::Panic, true))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| second.run(&mut cx, Op::Read, false))).is_err());
    assert_eq!(cx.calls.len(), 1);
}

#[test]
fn simultaneous_issuers_receive_each_increment_once() {
    let k3 = group(8, 8);
    let reports: Vec<_> = thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|id| {
                let mut worker = k3.worker(id).unwrap();
                scope.spawn(move || {
                    let mut cx = Context::default();
                    (0..128)
                        .map(|_| {
                            cx.conflict = true;
                            let (reply, _) = worker.run(&mut cx, Op::Add(0, 1), true);
                            assert_eq!((reply.attempts, reply.conflicts), (2, 1));
                            reply.result.unwrap()
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    let mut sorted = reports;
    sorted.sort_unstable();
    assert!(sorted.into_iter().eq(1..=1024));
    assert_eq!(k3.into_adapter().0.into_inner(), 1024);
}
