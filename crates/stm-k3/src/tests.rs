//! Scripted adapter outcomes exercise the coordinator independently of a backend.
use super::*;
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{atomic::AtomicU32, mpsc},
    time::{Duration, Instant},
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
    conflict: Option<u32>,
    hint: Option<usize>,
    queries: Cell<usize>,
    control: Option<(mpsc::Sender<usize>, mpsc::Receiver<()>)>,
}

#[derive(Default)]
struct Store {
    value: AtomicU32,
    alternates: Option<[usize; 3]>,
    alternate_queries: AtomicU32,
}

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

    fn conflict_key(&self, cx: &Context, request: Op) -> Option<usize> {
        assert_eq!(cx.calls.last(), Some(&(request, policy(1))));
        cx.queries.set(cx.queries.get() + 1);
        cx.hint
    }

    fn alternate_keys(&self, _request: Op) -> Option<[usize; 3]> {
        self.alternate_queries.fetch_add(1, SeqCst);
        self.alternates
    }

    fn run(&self, cx: &mut Context, request: Op, budget: Policy) -> Report<u32> {
        cx.calls.push((request, budget));
        if let Some(attempts) = cx.conflict.take() {
            assert_eq!(budget, policy(attempts));
            return exhausted(attempts, ConflictReason::Begin);
        }
        let result = match request {
            Op::Read => Ok(self.value.load(SeqCst)),
            Op::Add(_, amount) => Ok(self.value.fetch_add(amount, SeqCst) + amount),
            Op::Exhaust(n) => {
                assert_eq!(budget, policy(n));
                return exhausted(n, ConflictReason::Validation);
            }
            Op::Reject => Err(Error::Aborted(2)),
            Op::Pause(i) => {
                let (paused, resume) = cx.control.as_ref().unwrap();
                paused.send(i).unwrap();
                resume.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(self.value.load(SeqCst))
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
fn layout_changes_only_at_worker_count_boundaries() {
    assert_eq!((MAX_WORKERS, WIDTH), (65_535, 8));
    for workers in [0, 65_536, usize::MAX] {
        assert_eq!(BatchLayout::new(workers), Err(ConfigError::Workers));
        assert_eq!(
            K3::new(Store::default(), workers, 1, 1).err(),
            Some(ConfigError::Workers)
        );
    }
    for (workers, bits, width) in [
        (1, 8, 8),
        (255, 8, 8),
        (256, 10, 6),
        (1023, 10, 6),
        (1024, 12, 5),
        (4095, 12, 5),
        (4096, 16, 4),
        (65_535, 16, 4),
    ] {
        let layout = BatchLayout::new(workers).unwrap();
        assert_eq!((layout.id_bits(), layout.width()), (bits, width));
        let k3 = group(workers, 1);
        assert_eq!(k3.batch_layout(), layout);
        assert!(k3.worker(workers).is_none());
        let last = k3.worker(workers - 1).unwrap();
        assert_eq!(last.id(), workers - 1);
        assert!(k3.worker(last.id()).is_none());
        drop(last);
        assert!(k3.worker(workers - 1).is_some());
    }
}

#[test]
fn construction_and_unique_worker_lifetimes() {
    for (workers, keys, limit, error) in [
        (1, 0, 1, ConfigError::Keys),
        (1, 1, 0, ConfigError::Attempts),
        (1, usize::MAX, 1, ConfigError::Capacity),
    ] {
        assert_eq!(
            K3::new(Store::default(), workers, keys, limit).err(),
            Some(error)
        );
    }
    let k3 = group(255, 1);
    let handles: Vec<_> = (0..255).map(|id| k3.worker(id).unwrap()).collect();
    assert_eq!(handles[254].id(), 254);
    assert!(k3.worker(255).is_none());
    assert!(k3.worker(254).is_none());
    drop(handles);
    assert!(k3.worker(254).is_some());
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
        assert_eq!(cx.queries.get(), 0);
        assert_eq!(k3.adapter.alternate_queries.load(SeqCst), 0);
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
fn direct_conflicts_do_not_consult_a_hint() {
    for (request, active, limit) in [
        (Op::Read, true, 8),
        (Op::Add(2, 1), true, 8),
        (Op::Add(0, 1), false, 8),
        (Op::Add(0, 1), true, 1),
    ] {
        let k3 = group(1, limit);
        let mut cx = Context {
            conflict: Some(limit),
            hint: Some(1),
            ..Context::default()
        };
        let mut worker = k3.worker(0).unwrap();
        let (report, role) = worker.run(&mut cx, request, active);
        assert_eq!(role, Role::Solo);
        assert_eq!(report, exhausted(limit, ConflictReason::Begin));
        assert_eq!(cx.calls, [(request, policy(limit))]);
        assert_eq!(cx.queries.get(), 0);
        assert_eq!(k3.adapter.alternate_queries.load(SeqCst), 0);
        assert_eq!(k3.adapter.value.load(SeqCst), 0);
    }
}

#[test]
fn first_conflict_routes_to_the_hint_or_original_lane_and_reuses_the_slot() {
    let k3 = group(2, 4);
    let leader = k3.worker(0).unwrap();
    let mut worker = k3.worker(1).unwrap();
    let mut cx = Context::default();
    for (hint, expected) in [(Some(1), 1), (None, 0), (Some(2), 0)] {
        let lane = &k3.lanes[expected].0;
        let own = Op::Add(expected, 0);
        let lead = leader.admit(lane, own);
        cx.conflict = Some(1);
        cx.hint = hint;
        let request = Op::Exhaust(3);
        let (report, role) = thread::scope(|scope| {
            // Hold only the expected lane open until the caller joins or runs solo.
            let mut guard = PanicFlag::new(&k3.failed);
            let member = scope.spawn(|| worker.run(&mut cx, request, true));
            let start = Instant::now();
            while lane.load(SeqCst) == k3.layout.start(0).word && !member.is_finished() {
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::yield_now();
            }
            let mut leader_cx = Context::default();
            let (reply, role) = leader.finish(&mut leader_cx, own, lane, lead);
            assert_eq!(reply.result, Ok(0));
            assert!(matches!(role, Role::Leader(_)));
            guard.armed = false;
            let outcome = member.join().unwrap();
            assert_eq!(leader_cx.calls, [(own, policy(3)), (request, policy(3))]);
            outcome
        });
        assert!(matches!(role, Role::Member(prefix) if prefix.ids().eq([0, 1])));
        assert_eq!(report, exhausted(4, ConflictReason::Validation));
        assert_eq!(cx.queries.replace(0), 1);
        assert_eq!(cx.calls, [(request, policy(1))]);
        cx.calls.clear();
        assert_eq!(k3.adapter.value.load(SeqCst), 0);
        assert!(k3.lanes.iter().all(|lane| lane.0.load(SeqCst) == 0));
        assert!(k3.slots[1].message.try_lock().unwrap().is_none());
        assert!(!k3.slots[1].ready.load(SeqCst));
    }
    assert_eq!(worker.run(&mut cx, Op::Add(0, 7), true).0.result, Ok(7));
}

#[test]
fn multi_key_joins_only_the_first_open_batch_and_reuses_the_slot() {
    let store = Store {
        alternates: Some([2, 1, 0]),
        ..Store::default()
    };
    let k3 = K3::new(store, 3, 3, 4).unwrap();
    let leaders = [k3.worker(1).unwrap(), k3.worker(2).unwrap()];
    let mut worker = k3.worker(0).unwrap();
    let mut cx = Context::default();
    for (hint, expected, request, result) in [
        (
            Some(1),
            1,
            Op::Exhaust(3),
            Err(Error::RetryLimit {
                last: ConflictReason::Validation,
            }),
        ),
        (None, 2, Op::Add(0, 5), Ok(5)),
        (Some(3), 2, Op::Add(0, 7), Ok(12)),
    ] {
        for leader in &leaders {
            let lane = &k3.lanes[leader.id()].0;
            let own = Op::Add(leader.id(), 0);
            assert!(matches!(leader.admit(lane, own), Admission::Leader));
        }
        cx.hint = hint;
        cx.conflict = Some(1);
        let (report, role) = thread::scope(|scope| {
            let mut guard = PanicFlag::new(&k3.failed);
            let member = scope.spawn(|| worker.run(&mut cx, request, true));
            let start = Instant::now();
            while !member.is_finished()
                && leaders.iter().all(|leader| {
                    k3.lanes[leader.id()].0.load(SeqCst) == k3.layout.start(leader.id()).word
                })
            {
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::yield_now();
            }
            for leader in &leaders {
                let lane = &k3.lanes[leader.id()].0;
                let mut leader_cx = Context::default();
                let own = Op::Add(leader.id(), 0);
                let (_, role) = leader.finish(&mut leader_cx, own, lane, Admission::Leader);
                if leader.id() == expected {
                    assert!(matches!(role, Role::Leader(_)));
                    assert_eq!(leader_cx.calls, [(own, policy(3)), (request, policy(3))]);
                } else {
                    assert_eq!(role, Role::Solo);
                    assert_eq!(leader_cx.calls, [(own, policy(3))]);
                }
            }
            guard.armed = false;
            member.join().unwrap()
        });
        assert!(matches!(role, Role::Member(batch) if batch.ids().eq([expected, 0])));
        assert_eq!(report.result, result);
        assert_eq!(
            (report.attempts, report.conflicts),
            if result.is_ok() { (2, 1) } else { (4, 4) }
        );
        assert_eq!(cx.calls, [(request, policy(1))]);
        cx.calls.clear();
        assert_eq!(k3.adapter.alternate_queries.swap(0, SeqCst), 1);
        assert_eq!(k3.adapter.value.load(SeqCst), result.unwrap_or(0));
        assert!(k3.lanes.iter().all(|lane| lane.0.load(SeqCst) == 0));
        assert!(k3.slots[0].message.try_lock().unwrap().is_none());
        assert!(!k3.slots[0].ready.load(SeqCst));
    }
}

#[test]
fn multi_key_skips_full_duplicate_and_invalid_lanes_and_only_recruits_on_primary() {
    for workers in [255, 256, 1023, 1024, 4095, 4096, 65_535] {
        check_full_primary(workers);
    }
}

fn check_full_primary(workers: usize) {
    let store = Store {
        alternates: Some([usize::MAX, 1, 0]),
        ..Store::default()
    };
    let k3 = K3::new(store, workers, 2, 3).unwrap();
    let layout = k3.batch_layout();
    let width = layout.width();
    let mut cx = Context::default();
    let op = Op::Add(1, 1);
    let primary = &k3.lanes[1].0;
    let other = &k3.lanes[0].0;
    let mut staged = Vec::new();
    let ids: Vec<_> = (0..width - 1).chain([workers - 1]).collect();
    let mut expected = 0u64;
    for (index, &id) in ids.iter().enumerate() {
        let worker = k3.worker(id).unwrap();
        let (_, admission) = worker.route(1, op);
        expected |= (id as u64 + 1) << (index * layout.id_bits());
        assert_eq!(primary.load(SeqCst), expected);
        let batch = layout.batch(expected);
        assert_eq!(batch.full(), index + 1 == width);
        assert_eq!(batch.ids().len(), index + 1);
        assert!(batch.ids().eq(ids[..=index].iter().copied()));
        staged.push((worker, admission));
    }
    let extra = k3.worker(workers - 2).unwrap();
    let (_, solo) = extra.route(1, op);
    assert!(matches!(solo, Admission::Solo));
    assert_eq!(primary.load(SeqCst), expected);
    assert_eq!(other.load(SeqCst), 0);
    assert_eq!(extra.finish(&mut cx, op, primary, solo).0.result, Ok(1));
    let leader = k3.worker(workers - 3).unwrap();
    let own = Op::Add(0, 1);
    let lead = leader.admit(other, own);
    let (_, member) = extra.route(1, op);
    assert!(
        matches!(member, Admission::Member(batch) if batch.ids().eq([leader.id(), extra.id()]))
    );
    assert_eq!(leader.finish(&mut cx, own, other, lead).0.result, Ok(2));
    assert_eq!(extra.finish(&mut cx, op, other, member).0.result, Ok(3));
    for (index, (worker, admission)) in staged.into_iter().enumerate() {
        let (reply, role) = worker.finish(&mut cx, op, primary, admission);
        assert_eq!(reply.result, Ok(index as u32 + 4));
        match role {
            Role::Leader(turns) if index == 0 => {
                assert!(turns.batches().eq([layout.batch(expected)]));
            }
            Role::Member(prefix) if index > 0 => {
                assert!(prefix.ids().eq(ids[..=index].iter().copied()))
            }
            _ => panic!("unexpected role"),
        }
    }
    assert_eq!(k3.adapter.value.load(SeqCst), width as u32 + 3);
    assert!(k3.lanes.iter().all(|lane| lane.0.load(SeqCst) == 0));
    assert!(
        k3.slots
            .iter()
            .all(|slot| !slot.ready.load(SeqCst) && slot.message.try_lock().unwrap().is_none())
    );
}

#[test]
fn solo_exhaustion_counts_the_first_conflict_and_preserves_the_last_reason() {
    for limit in [2, 3, 8, 16, u32::MAX] {
        let k3 = group(1, limit);
        let mut w = k3.worker(0).unwrap();
        let mut cx = Context {
            conflict: Some(1),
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
        cx.conflict = Some(1);
        let (next, _) = w.run(&mut cx, Op::Add(0, 4), true);
        assert_eq!((next.result, next.attempts, next.conflicts), (Ok(4), 2, 1));
    }
}

#[test]
fn full_group_preserves_order_payload_and_independent_results() {
    let k3 = group(255, u32::MAX);
    let lane = &k3.lanes[0].0;
    let mut cx = Context::default();
    let ids = [253, 32, 31, 127, 0, 63, 128, 254];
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
    assert_eq!(lane.load(SeqCst), 0xff81_4001_8020_21fe);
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
    assert_eq!(k3.adapter.value.load(SeqCst), 125);
}

#[test]
fn delayed_append_can_join_an_identical_later_recruitment() {
    let k3 = group(255, 2);
    let lane = &k3.lanes[0].0;
    let mut cx = Context::default();
    let leader = k3.worker(0).unwrap();
    let peer = k3.worker(254).unwrap();
    let late = k3.worker(2).unwrap();
    let op = Op::Add(0, 1);
    let first = leader.admit(lane, op);
    let joined = peer.admit(lane, op);
    let old = k3.layout.batch(lane.load(SeqCst));
    assert_eq!(leader.finish(&mut cx, op, lane, first).0.result, Ok(1));
    assert_eq!(peer.finish(&mut cx, op, lane, joined).0.result, Ok(2));
    assert_eq!(lane.load(SeqCst), 0);
    let second = leader.admit(lane, op);
    let joined = peer.admit(lane, op);
    let delayed = late.append(lane, old, Op::Add(0, 10));
    assert!(matches!(delayed, Admission::Member(prefix) if prefix.ids().eq([0, 254, 2])));
    assert_eq!(leader.finish(&mut cx, op, lane, second).0.result, Ok(3));
    assert_eq!(peer.finish(&mut cx, op, lane, joined).0.result, Ok(4));
    assert_eq!(
        late.finish(&mut cx, Op::Add(0, 10), lane, delayed).0.result,
        Ok(14)
    );
    assert_eq!(k3.adapter.value.load(SeqCst), 14);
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
        owner: k3.layout.start(0),
        remaining: MAX_TURNS,
    };
    let observed = k3.layout.batch(lane.load(SeqCst));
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
    for workers in [4, 1023, 4095, 65_535] {
        check_three_turns(workers);
    }
}

fn check_three_turns(workers: usize) {
    let k3 = group(workers, 8);
    let lane = &k3.lanes[0].0;
    let owner = workers - 1;
    let leader = k3.worker(owner).unwrap();
    let peer = k3.worker(owner - 1).unwrap();
    let second = k3.worker(owner - 2).unwrap();
    let third = k3.worker(0).unwrap();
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
        assert_eq!(
            batches,
            [
                vec![owner, peer.id()],
                vec![owner, second.id()],
                vec![owner, peer.id(), third.id()]
            ]
        );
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
    assert_eq!(k3.into_adapter().value.into_inner(), 2);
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
    check_concurrent_increments(group(8, 8), 1);
}

#[test]
fn multi_key_simultaneous_issuers_receive_each_increment_once() {
    let store = Store {
        alternates: Some([0, 1, 2]),
        ..Store::default()
    };
    check_concurrent_increments(K3::new(store, 8, 3, 8).unwrap(), 3);
}

fn check_concurrent_increments(k3: K3<Store>, keys: usize) {
    let reports: Vec<_> = thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|id| {
                let mut worker = k3.worker(id).unwrap();
                scope.spawn(move || {
                    let mut cx = Context::default();
                    (0..128)
                        .map(|i| {
                            cx.conflict = Some(1);
                            let (reply, _) = worker.run(&mut cx, Op::Add((id + i) % keys, 1), true);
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
    assert_eq!(k3.into_adapter().value.into_inner(), 1024);
}
