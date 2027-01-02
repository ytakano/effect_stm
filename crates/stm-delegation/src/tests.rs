//! Scripted adapter outcomes exercise the coordinator independently of a backend.
use super::*;
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{atomic::AtomicU32, mpsc},
    time::{Duration, Instant},
    vec,
};
use stm::ConflictReason;

impl<A: Adapter<E>, E: Failure> Worker<'_, A, E> {
    // Tests that stage admissions manually expect every peer to run.
    fn finish(
        &self,
        cx: &mut A::Context,
        request: A::Request,
        lane: &AtomicU64,
        admission: Admission,
    ) -> RunReport<A::Output, E> {
        self.try_finish(cx, request, lane, admission).unwrap()
    }
}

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

fn group(workers: usize, limit: u32) -> Group<Store> {
    Group::new_with_yield_hook(Store::default(), workers, 2, limit, thread::yield_now).unwrap()
}

#[test]
fn group_requires_a_reply_hook_only_for_delegation_without_std() {
    for (workers, limit) in [(1, 2), (2, 1)] {
        let group = Group::new(Store::default(), workers, 1, limit).unwrap();
        let mut worker = group.worker().unwrap();
        let mut cx = Context::default();
        let request = Op::Add(0, 5);
        let (report, role) = worker.run(&mut cx, request, true);
        assert_eq!((report.result, role), (Ok(5), Role::Solo));
        assert_eq!(cx.calls, [(request, policy(limit))]);
    }

    let implicit = Group::new(Store::default(), 2, 1, 2);
    #[cfg(feature = "std")]
    assert!(implicit.unwrap().worker().unwrap().can_delegate());
    #[cfg(not(feature = "std"))]
    assert_eq!(implicit.err(), Some(ConfigError::MissingYieldHook));

    let explicit = Group::new_with_yield_hook(Store::default(), 2, 1, 2, spin_loop).unwrap();
    assert!(explicit.worker().unwrap().can_delegate());
}

#[test]
fn layout_changes_only_at_capacity_boundaries() {
    assert_eq!((MAX_DELEGATES, WIDTH), (65_535, 8));
    for workers in [0, 65_536, usize::MAX] {
        assert_eq!(BatchLayout::new(workers), Err(ConfigError::Delegates));
        assert_eq!(
            Group::new(Store::default(), workers, 1, 1).err(),
            Some(ConfigError::Delegates)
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
        let coordinator = group(workers, 1);
        assert_eq!(coordinator.batch_layout(), layout);
        #[cfg(feature = "std")]
        assert!(coordinator.blocks.iter().all(|entry| entry.get().is_none()));
        let last = layout.start(workers - 1);
        assert_eq!(last.word, workers as u64);
        assert!(last.ids().eq([workers - 1]));
    }
}

#[test]
fn construction_rejects_invalid_lanes_and_attempts() {
    for (workers, keys, limit, error) in [
        (65_536, 0, 2, ConfigError::Delegates),
        (2, 0, 2, ConfigError::Keys),
        (2, 1, 0, ConfigError::Attempts),
        #[cfg(not(feature = "std"))]
        (2, usize::MAX, 2, ConfigError::MissingYieldHook),
        (1, usize::MAX, 1, ConfigError::Capacity),
    ] {
        assert_eq!(
            Group::new(Store::default(), workers, keys, limit).err(),
            Some(error)
        );
    }
}

#[cfg(feature = "std")]
#[test]
fn lazy_block_allocation_failure_preserves_the_last_id() {
    let group = group(BLOCK_SIZE + 1, 8);
    let initial = group.allocated_bytes();
    let first: Vec<_> = (0..BLOCK_SIZE).map(|_| group.worker().unwrap()).collect();
    let after = group.allocated_bytes();
    assert_eq!(after - initial, BLOCK_SIZE * size_of::<Slot<Op, u32>>());
    let slot = group.slot(0);
    let failed = group.register(|count| {
        assert_eq!(count, 1);
        Err(ConfigError::Capacity)
    });
    assert_eq!(failed.err(), Some(WorkerError::Capacity));
    assert_eq!(group.allocated_bytes(), after);
    assert!(group.blocks[1].get().is_none());
    let last = group.worker().unwrap();
    assert_eq!(last.id(), Some(BLOCK_SIZE));
    assert_eq!(group.allocated_bytes() - after, size_of::<Slot<Op, u32>>());
    assert!(std::ptr::eq(slot, group.slot(0)));
    let mut direct = group.worker().unwrap();
    assert_eq!(direct.id(), None);
    drop(last);
    let mut cx = Context::default();
    let op = Op::Add(1, 5);
    assert_eq!(direct.run(&mut cx, op, true).0.result, Ok(5));
    assert_eq!(cx.calls, [(op, policy(8))]);
    assert_eq!(direct.id(), None);
    assert_eq!(group.worker().unwrap().id(), Some(BLOCK_SIZE));
    drop(first);
    assert!(std::ptr::eq(slot, group.slot(0)));
}

#[cfg(not(feature = "std"))]
#[test]
fn mailbox_allocation_failure_is_reported_at_construction() {
    let failed = Group::new_with_slots(
        Store::default(),
        65,
        2,
        8,
        Some(thread::yield_now),
        |count| {
            assert_eq!(count, 65);
            Err(ConfigError::Capacity)
        },
    );
    assert_eq!(failed.err(), Some(ConfigError::Capacity));
}

#[test]
fn registration_exhaustion_and_reuse_across_bitmap_boundaries() {
    for capacity in [1, 2, 63, 64, 65, 127, 128, 255, 256, 65_535] {
        let group = group(capacity, 8);
        #[cfg(not(feature = "std"))]
        let initial = {
            assert_eq!(group.slots.len(), capacity);
            assert_eq!(group.used.len(), capacity.div_ceil(64));
            let bytes = group.lanes.capacity() * size_of::<Lane>()
                + group.slots.capacity() * size_of::<Slot<Op, u32>>()
                + group.used.capacity() * size_of::<AtomicU64>();
            assert_eq!(group.allocated_bytes(), bytes);
            bytes
        };
        let mut workers: Vec<_> = (0..capacity).map(|_| group.worker().unwrap()).collect();
        assert!(workers.iter().map(Worker::id).eq((0..capacity).map(Some)));
        let mut direct = group.worker().unwrap();
        assert_eq!(direct.id(), None);
        drop(workers.pop().unwrap());
        let mut cx = Context::default();
        let op = Op::Add(0, 7);
        let (report, role) = direct.run(&mut cx, op, true);
        assert_eq!(
            (report.result, role, direct.id()),
            (Ok(7), Role::Solo, None)
        );
        assert_eq!(cx.calls, [(op, policy(8))]);
        let last = group.worker().unwrap();
        assert_eq!(last.id(), Some(capacity - 1));
        assert_eq!(group.worker().unwrap().id(), None);
        drop(last);
        drop(workers);
        #[cfg(not(feature = "std"))]
        assert_eq!(group.allocated_bytes(), initial);
    }
}

#[test]
fn simultaneous_registration_and_return_do_not_duplicate_ids() {
    use std::sync::Barrier;
    for pinned in [0, 62] {
        let group = group(pinned + 4, 3);
        let _held: Vec<_> = (0..pinned).map(|_| group.worker().unwrap()).collect();
        let barrier = Barrier::new(8);
        thread::scope(|scope| {
            for _ in 0..8 {
                let mut handles = Vec::new();
                for _ in 0..8 {
                    handles.push(scope.spawn(|| {
                        barrier.wait();
                        let worker = group.worker();
                        barrier.wait();
                        worker.unwrap().id()
                    }));
                }
                let mut ids = handles
                    .into_iter()
                    .filter_map(|h| h.join().unwrap())
                    .collect::<Vec<_>>();
                ids.sort_unstable();
                assert!(ids.into_iter().eq(pinned..pinned + 4));
            }
        });
    }
}

#[cfg(not(feature = "std"))]
#[test]
fn claiming_and_returning_different_ids_in_one_word_preserves_both_updates() {
    let group = group(2, 3);
    let start = std::sync::Barrier::new(2);
    for _ in 0..32 {
        let first = group.worker().unwrap();
        let second = group.worker().unwrap();
        assert_eq!((first.id(), second.id()), (Some(0), Some(1)));
        drop(first);
        // ID 0 is the lowest free bit regardless of when ID 1 is released.
        let claimed = thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                drop(second);
            });
            start.wait();
            group.worker().unwrap()
        });
        assert_eq!(claimed.id(), Some(0));
        let returned = group.worker().unwrap();
        assert_eq!(returned.id(), Some(1));
        assert_eq!(group.worker().unwrap().id(), None);
    }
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
        let coordinator = group(2, limit);
        let mut cx = Context::default();
        let mut w = coordinator.worker().unwrap();
        let (receipt, role) = w.run(&mut cx, op, active);
        assert_eq!(cx.queries.get(), 0);
        assert_eq!(coordinator.adapter.alternate_queries.load(SeqCst), 0);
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
        assert!(
            coordinator
                .lanes
                .iter()
                .all(|lane| lane.0.load(SeqCst) == 0)
        );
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
        let coordinator = group(2, limit);
        let mut cx = Context {
            conflict: Some(limit),
            hint: Some(1),
            ..Context::default()
        };
        let mut worker = coordinator.worker().unwrap();
        let (report, role) = worker.run(&mut cx, request, active);
        assert_eq!(role, Role::Solo);
        assert_eq!(report, exhausted(limit, ConflictReason::Begin));
        assert_eq!(cx.calls, [(request, policy(limit))]);
        assert_eq!(cx.queries.get(), 0);
        assert_eq!(coordinator.adapter.alternate_queries.load(SeqCst), 0);
        assert_eq!(coordinator.adapter.value.load(SeqCst), 0);
    }
}

#[test]
fn first_conflict_routes_to_the_hint_or_original_lane_and_reuses_the_slot() {
    static YIELDS: AtomicU32 = AtomicU32::new(0);
    assert_eq!(SPINS, 32);
    let coordinator = Group::new_with_yield_hook(Store::default(), 2, 2, 4, || {
        YIELDS.fetch_add(1, SeqCst);
        thread::yield_now();
    })
    .unwrap();
    let leader = coordinator.worker().unwrap();
    let mut worker = coordinator.worker().unwrap();
    let mut cx = Context::default();
    for (hint, expected) in [(Some(1), 1), (None, 0), (Some(2), 0)] {
        let lane = &coordinator.lanes[expected].0;
        let own = Op::Add(expected, 0);
        let lead = leader.admit(lane, own);
        cx.conflict = Some(1);
        cx.hint = hint;
        let request = Op::Exhaust(3);
        YIELDS.store(0, SeqCst);
        let (report, role) = thread::scope(|scope| {
            // Leave the member waiting through two complete polling rounds.
            let mut guard = PanicFlag::new(&coordinator.failed);
            let member = scope.spawn(|| worker.run(&mut cx, request, true));
            let start = Instant::now();
            while YIELDS.load(SeqCst) < 2 && !member.is_finished() {
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::yield_now();
            }
            assert!(YIELDS.load(SeqCst) >= 2);
            assert_ne!(lane.load(SeqCst), coordinator.layout.start(0).word);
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
        assert_eq!(coordinator.adapter.value.load(SeqCst), 0);
        assert!(
            coordinator
                .lanes
                .iter()
                .all(|lane| lane.0.load(SeqCst) == 0)
        );
        assert!(coordinator.slot(1).message.try_lock().unwrap().is_none());
        assert!(!coordinator.slot(1).ready.load(SeqCst));
    }
    assert_eq!(worker.run(&mut cx, Op::Add(0, 7), true).0.result, Ok(7));
}

#[test]
fn multi_key_joins_only_the_first_open_batch_and_reuses_the_slot() {
    let store = Store {
        alternates: Some([2, 1, 0]),
        ..Store::default()
    };
    let coordinator = Group::new_with_yield_hook(store, 3, 3, 4, thread::yield_now).unwrap();
    let mut worker = coordinator.worker().unwrap();
    let leaders = [coordinator.worker().unwrap(), coordinator.worker().unwrap()];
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
            let lane = &coordinator.lanes[leader.id().unwrap()].0;
            let own = Op::Add(leader.id().unwrap(), 0);
            assert!(matches!(leader.admit(lane, own), Admission::Leader));
        }
        cx.hint = hint;
        cx.conflict = Some(1);
        let (report, role) = thread::scope(|scope| {
            let mut guard = PanicFlag::new(&coordinator.failed);
            let member = scope.spawn(|| worker.run(&mut cx, request, true));
            let start = Instant::now();
            while !member.is_finished()
                && leaders.iter().all(|leader| {
                    coordinator.lanes[leader.id().unwrap()].0.load(SeqCst)
                        == coordinator.layout.start(leader.id().unwrap()).word
                })
            {
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::yield_now();
            }
            for leader in &leaders {
                let lane = &coordinator.lanes[leader.id().unwrap()].0;
                let mut leader_cx = Context::default();
                let own = Op::Add(leader.id().unwrap(), 0);
                let (_, role) = leader.finish(&mut leader_cx, own, lane, Admission::Leader);
                if leader.id().unwrap() == expected {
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
        #[cfg(feature = "wait-timing")]
        assert_eq!(worker.alternate, (expected == 2).then_some(true));
        assert_eq!(report.result, result);
        assert_eq!(
            (report.attempts, report.conflicts),
            if result.is_ok() { (2, 1) } else { (4, 4) }
        );
        assert_eq!(cx.calls, [(request, policy(1))]);
        cx.calls.clear();
        assert_eq!(coordinator.adapter.alternate_queries.swap(0, SeqCst), 1);
        assert_eq!(coordinator.adapter.value.load(SeqCst), result.unwrap_or(0));
        assert!(
            coordinator
                .lanes
                .iter()
                .all(|lane| lane.0.load(SeqCst) == 0)
        );
        assert!(coordinator.slot(0).message.try_lock().unwrap().is_none());
        assert!(!coordinator.slot(0).ready.load(SeqCst));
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
    let coordinator = Group::new_with_yield_hook(store, workers, 2, 3, thread::yield_now).unwrap();
    let layout = coordinator.batch_layout();
    let width = layout.width();
    let mut cx = Context::default();
    let op = Op::Add(1, 1);
    let primary = &coordinator.lanes[1].0;
    let other = &coordinator.lanes[0].0;
    let handles: Vec<_> = (0..workers)
        .map(|_| coordinator.worker().unwrap())
        .collect();
    let mut staged = Vec::new();
    let ids: Vec<_> = (0..width - 1).chain([workers - 1]).collect();
    let mut expected = 0u64;
    for (index, &id) in ids.iter().enumerate() {
        let worker = &handles[id];
        let (_, admission) = worker.route(1, op);
        expected |= (id as u64 + 1) << (index * layout.id_bits());
        assert_eq!(primary.load(SeqCst), expected);
        let batch = layout.batch(expected);
        assert_eq!(batch.full(), index + 1 == width);
        assert_eq!(batch.ids().len(), index + 1);
        assert!(batch.ids().eq(ids[..=index].iter().copied()));
        staged.push((worker, admission));
    }
    let extra = &handles[workers - 2];
    let (_, solo) = extra.route(1, op);
    assert!(matches!(solo, Admission::Solo));
    assert_eq!(primary.load(SeqCst), expected);
    assert_eq!(other.load(SeqCst), 0);
    assert_eq!(extra.finish(&mut cx, op, primary, solo).0.result, Ok(1));
    let leader = &handles[workers - 3];
    let own = Op::Add(0, 1);
    let lead = leader.admit(other, own);
    let (_, member) = extra.route(1, op);
    assert!(
        matches!(member, Admission::Member(batch) if batch.ids().eq([leader.id().unwrap(), extra.id().unwrap()]))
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
    assert_eq!(coordinator.adapter.value.load(SeqCst), width as u32 + 3);
    assert!(
        coordinator
            .lanes
            .iter()
            .all(|lane| lane.0.load(SeqCst) == 0)
    );
    assert!(
        (0..workers)
            .map(|id| coordinator.slot(id))
            .all(|slot| !slot.ready.load(SeqCst) && slot.message.try_lock().unwrap().is_none())
    );
}

#[test]
fn solo_exhaustion_counts_the_first_conflict_and_preserves_the_last_reason() {
    for limit in [2, 3, 8, 16, u32::MAX] {
        let coordinator = group(2, limit);
        let mut w = coordinator.worker().unwrap();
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
fn container_failures_survive_handoff_and_do_not_trigger_retries() {
    use stm::{containers::Failure::Full, dispatch::SharedError};

    struct Typed;
    impl Adapter<SharedError> for Typed {
        type Request = Result<u32, SharedError>;
        type Context = Vec<Policy>;
        type Output = u32;

        fn key(&self, _: Self::Request) -> Option<usize> {
            Some(0)
        }

        fn run(
            &self,
            cx: &mut Self::Context,
            result: Self::Request,
            policy: Policy,
        ) -> Report<u32, SharedError> {
            cx.push(policy);
            Report {
                result,
                attempts: 1,
                conflicts: 0,
            }
        }
    }

    let group = Group::new_with_yield_hook(Typed, 2, 1, 8, thread::yield_now).unwrap();
    let leader = group.worker().unwrap();
    let mut member = group.worker().unwrap();
    let lane = &group.lanes[0].0;
    let failure = Err(SharedError::Container(Full));
    let lead = leader.admit(lane, Ok(37));
    let joined = member.admit(lane, failure);
    let mut executor = Vec::new();
    let mut issuer = Vec::new();
    assert_eq!(
        leader.finish(&mut executor, Ok(37), lane, lead).0.result,
        Ok(37)
    );
    let (reply, role) = member.finish(&mut issuer, failure, lane, joined);
    assert!(matches!(role, Role::Member(_)));
    assert_eq!(
        (reply.result, reply.attempts, reply.conflicts),
        (failure, 2, 1)
    );
    assert_eq!(executor, [policy(7), policy(7)]);
    assert!(issuer.is_empty());

    let (direct, role) = member.run(&mut issuer, failure, true);
    assert_eq!(
        (direct.result, direct.attempts, role),
        (failure, 1, Role::Solo)
    );
    assert_eq!(issuer, [policy(1)]);
}

#[test]
fn full_group_preserves_order_payload_and_independent_results() {
    let coordinator = group(255, u32::MAX);
    let lane = &coordinator.lanes[0].0;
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
    let handles: Vec<_> = (0..255).map(|_| coordinator.worker().unwrap()).collect();
    let staged: Vec<_> = ids
        .into_iter()
        .zip(calls)
        .map(|(id, (op, result))| {
            let w = &handles[id];
            let admission = w.admit(lane, op);
            (w, admission, op, result)
        })
        .collect();
    assert_eq!(lane.load(SeqCst), 0xff81_4001_8020_21fe);
    let extra = &handles[5];
    assert!(matches!(
        extra.admit(lane, Op::Add(0, 128)),
        Admission::Solo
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
    assert_eq!(coordinator.adapter.value.load(SeqCst), 125);
}

#[test]
fn delayed_append_can_join_an_identical_later_recruitment() {
    let coordinator = group(255, 2);
    let lane = &coordinator.lanes[0].0;
    let mut cx = Context::default();
    let leader = coordinator.worker().unwrap();
    let peer = coordinator.worker().unwrap();
    let late = coordinator.worker().unwrap();
    let op = Op::Add(0, 1);
    let first = leader.admit(lane, op);
    let joined = peer.admit(lane, op);
    let old = coordinator.layout.batch(lane.load(SeqCst));
    assert_eq!(leader.finish(&mut cx, op, lane, first).0.result, Ok(1));
    assert_eq!(peer.finish(&mut cx, op, lane, joined).0.result, Ok(2));
    assert_eq!(lane.load(SeqCst), 0);
    drop(peer);
    drop(leader);
    let leader = coordinator.worker().unwrap();
    let peer = coordinator.worker().unwrap();
    assert_eq!((leader.id(), peer.id()), (Some(0), Some(1)));
    let second = leader.admit(lane, op);
    let joined = peer.admit(lane, op);
    let delayed = late.append(lane, old, Op::Add(0, 10));
    assert!(matches!(delayed, Admission::Member(prefix) if prefix.ids().eq([0, 1, 2])));
    assert_eq!(leader.finish(&mut cx, op, lane, second).0.result, Ok(3));
    assert_eq!(peer.finish(&mut cx, op, lane, joined).0.result, Ok(4));
    assert_eq!(
        late.finish(&mut cx, Op::Add(0, 10), lane, delayed).0.result,
        Ok(14)
    );
    assert_eq!(coordinator.adapter.value.load(SeqCst), 14);
}

#[test]
fn empty_observation_does_not_drop_a_racing_append_and_loser_runs_solo() {
    let coordinator = group(3, 3);
    let lane = &coordinator.lanes[0].0;
    let mut cx = Context::default();
    let leader = coordinator.worker().unwrap();
    let winner = coordinator.worker().unwrap();
    let loser = coordinator.worker().unwrap();
    let op = Op::Add(0, 2);
    assert!(matches!(leader.admit(lane, op), Admission::Leader));
    let mut recruitment = Recruitment {
        lane,
        owner: coordinator.layout.start(0),
        remaining: MAX_TURNS,
    };
    let observed = coordinator.layout.batch(lane.load(SeqCst));
    let joined = winner.admit(lane, op);
    let lost = loser.append(lane, observed, Op::Add(0, 10));
    assert!(matches!(lost, Admission::Solo));
    assert!(coordinator.slot(2).message.try_lock().unwrap().is_none());
    let final_batch = recruitment.take(observed).unwrap();
    assert!(final_batch.ids().eq([0, 1]));
    assert_eq!(lane.load(SeqCst), 0);
    assert!(recruitment.next().is_none());
    let slot = coordinator.slot(1);
    slot.send(Delivery::Completed(coordinator.adapter.run(
        &mut cx,
        slot.take_request(),
        policy(2),
    )));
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
    let coordinator = group(workers, 8);
    let lane = &coordinator.lanes[0].0;
    let owner = 0;
    let leader = coordinator.worker().unwrap();
    let peer = coordinator.worker().unwrap();
    let second = coordinator.worker().unwrap();
    let third = coordinator.worker().unwrap();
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
        // The previous leader is still serving the third batch. Its
        // earlier replies are already available, and the lane is free.
        assert_eq!(
            second.finish(&mut cx, Op::Pause(1), lane, next).0.result,
            Ok(2)
        );
        assert_eq!(
            peer.finish(&mut cx, Op::Add(0, 3), lane, again).0.result,
            Ok(5)
        );
        let op = Op::Add(0, 4);
        let lead = second.admit(lane, op);
        let joined = peer.admit(lane, op);
        assert!(matches!(lead, Admission::Leader));
        assert_eq!(second.finish(&mut cx, op, lane, lead).0.result, Ok(9));
        assert_eq!(peer.finish(&mut cx, op, lane, joined).0.result, Ok(13));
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
                vec![owner, peer.id().unwrap()],
                vec![owner, second.id().unwrap()],
                vec![owner, peer.id().unwrap(), third.id().unwrap()]
            ]
        );
        assert_eq!(
            third.finish(&mut cx, Op::Pause(2), lane, last).0.result,
            Ok(13)
        );
    });
}

#[test]
fn polling_stops_at_the_smaller_of_delegate_capacity_and_packed_width() {
    for q in 2..=9 {
        let layout = BatchLayout::new(q).unwrap();
        assert_eq!(layout.width(), 8);
        let shift = layout.last_shift(q);
        let mut batch = layout.start(0);
        for id in 1..q.min(8) {
            assert_eq!(batch.word >> shift, 0);
            batch = batch.append(id);
        }
        assert_ne!(batch.word >> shift, 0);
        assert_eq!(batch.full(), q >= 8);
    }
}

#[test]
fn reply_sent_between_last_poll_and_poison_is_preserved() {
    let slot = Slot::<Op, u32>::default();
    let failed = AtomicBool::new(false);
    assert!(!slot.ready.load(SeqCst));
    slot.send(Delivery::Completed(Report {
        result: Ok(42),
        attempts: 1,
        conflicts: 0,
    }));
    failed.store(true, SeqCst);
    let unexpected_yield = || panic!("poison must skip the yield hook");
    slot.after_spin(&failed, unexpected_yield);
    assert!(matches!(
        slot.receive(&failed, unexpected_yield),
        Delivery::Completed(Report { result: Ok(42), .. })
    ));
    assert!(!slot.ready.load(SeqCst));
    assert!(slot.message.try_lock().unwrap().is_none());
}

#[test]
fn poison_after_handback_forbids_a_local_retry() {
    static WAITING: AtomicBool = AtomicBool::new(false);
    static RESUME: AtomicBool = AtomicBool::new(false);
    let group = group(2, 3).with_yield_hook(|| {
        WAITING.store(true, SeqCst);
        let start = Instant::now();
        while !RESUME.load(SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::yield_now();
        }
    });
    let leader = group.worker().unwrap();
    let mut member = group.worker().unwrap();
    let lane = &group.lanes[0].0;
    let op = Op::Add(0, 1);
    assert!(matches!(leader.admit(lane, op), Admission::Leader));
    let mut cx = Context {
        conflict: Some(1),
        ..Context::default()
    };
    thread::scope(|scope| {
        let job = scope.spawn(|| member.run(&mut cx, op, true));
        let start = Instant::now();
        while !WAITING.load(SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::yield_now();
        }
        let slot = group.slot(1);
        assert_eq!(slot.take_request(), op);
        slot.send(Delivery::NotStarted);
        group.failed.store(true, SeqCst);
        RESUME.store(true, SeqCst);
        assert!(job.join().is_err());
    });
    assert_eq!(cx.calls, [(op, policy(1))]);
    assert_eq!(group.adapter.value.load(SeqCst), 0);
    assert!(!group.slot(1).ready.load(SeqCst));
}

#[test]
fn unwinding_yield_hook_poisons_group_without_reclaiming_the_request() {
    let group = group(2, 4).with_yield_hook(|| panic!("injected yield failure"));
    let leader = group.worker().unwrap();
    let mut member = group.worker().unwrap();
    let lane = &group.lanes[0].0;
    let own = Op::Add(0, 1);
    let delegated = Op::Add(0, 7);
    let lead = leader.admit(lane, own);
    let mut issuer = Context {
        conflict: Some(1),
        ..Context::default()
    };
    thread::scope(|scope| {
        let mut guard = PanicFlag::new(&group.failed);
        let job = scope.spawn(|| member.run(&mut issuer, delegated, true));
        let start = Instant::now();
        while !job.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::yield_now();
        }
        assert!(job.join().is_err());
        guard.armed = false;
    });
    assert_eq!(issuer.calls, [(delegated, policy(1))]);
    assert!(group.failed.load(SeqCst));
    drop(member);
    assert_eq!(group.worker().err(), Some(WorkerError::Poisoned));
    // The original leader still owns the request and can commit it once.
    let mut executor = Context::default();
    let (report, role) = leader.finish(&mut executor, own, lane, lead);
    assert!(matches!(role, Role::Leader(_)));
    assert_eq!(report.result, Ok(1));
    assert_eq!(executor.calls, [(own, policy(3)), (delegated, policy(3))]);
    assert_eq!(group.adapter.value.load(SeqCst), 8);
}

#[test]
fn poison_blocks_new_calls_and_unanswered_followers_never_resubmit() {
    let coordinator = group(5, 4);
    let lane = &coordinator.lanes[0].0;
    let leader = coordinator.worker().unwrap();
    let mut cx = Context::default();
    let op = Op::Add(0, 1);
    let lead = leader.admit(lane, op);
    let peers: Vec<_> = [op, Op::Panic, op]
        .into_iter()
        .map(|op| {
            let w = coordinator.worker().unwrap();
            let joined = w.admit(lane, op);
            (w, op, joined)
        })
        .collect();
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _guard = PanicFlag::new(&coordinator.failed);
            leader.finish(&mut cx, op, lane, lead)
        }))
        .is_err()
    );
    assert!(coordinator.failed.load(SeqCst));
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
    assert_eq!(coordinator.worker().err(), Some(WorkerError::Poisoned));
    #[cfg(feature = "std")]
    assert_eq!(*coordinator.free.lock().unwrap(), [4]);
    #[cfg(not(feature = "std"))]
    assert_eq!(coordinator.used[0].load(SeqCst), !(1 << 4));
    assert_eq!(coordinator.into_adapter().value.into_inner(), 2);
}

#[test]
fn successful_call_during_unrelated_unwind_leaves_group_usable() {
    struct OnDrop<'a>(Worker<'a, Store>, Context);

    impl Drop for OnDrop<'_> {
        fn drop(&mut self) {
            let _ = self.0.run(&mut self.1, Op::Add(0, 2), true);
        }
    }

    let coordinator = group(1, 2);
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _on_drop = OnDrop(coordinator.worker().unwrap(), Context::default());
            panic!("unrelated panic");
        }))
        .is_err()
    );
    let mut worker = coordinator.worker().unwrap();
    let (report, _) = worker.run(&mut Context::default(), Op::Read, false);
    assert_eq!(report.result, Ok(2));
}

#[test]
fn public_panic_disables_existing_handles() {
    let coordinator = group(2, 2);
    let mut first = coordinator.worker().unwrap();
    let mut second = coordinator.worker().unwrap();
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
    check_concurrent_increments(
        Group::new_with_yield_hook(store, 8, 3, 8, thread::yield_now).unwrap(),
        3,
    );
}

fn check_concurrent_increments(coordinator: Group<Store>, keys: usize) {
    let reports: Vec<_> = thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|id| {
                let mut worker = coordinator.worker().unwrap();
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
    assert_eq!(coordinator.into_adapter().value.into_inner(), 1024);
}
