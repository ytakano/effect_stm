use super::*;
use crate::Role;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    vec,
    vec::Vec,
};
use stm::ConflictReason;
use stm_backends::Norec;

struct Db(usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Op {
    Read,
    Exhaust,
    Retry,
    Abort,
    Panic,
    Closed,
    CloseOnRetry,
    Blocked,
}

const LIMIT: Error = Error::RetryLimit {
    last: ConflictReason::Validation,
};

impl Store for &Db {
    type Backend = Norec;
    type Failure = Error;
    type Context = Vec<(Op, Policy)>;
    type Request = Op;
    type Reply = u32;

    fn key_count(&self) -> usize {
        self.0
    }

    fn context(&self) -> Self::Context {
        Vec::new()
    }

    fn conflict_slot(cx: &Self::Context) -> Option<usize> {
        let &(op, actual) = cx.last().unwrap();
        assert!(matches!(op, Op::Retry | Op::CloseOnRetry));
        assert_eq!(
            actual,
            policy(1).with_instruction_budget(actual.instruction_budget())
        );
        Some(0)
    }

    fn can_execute(cx: &Self::Context, op: Op) -> bool {
        assert_eq!(cx.last(), Some(&(Op::Retry, policy(7))));
        !matches!(op, Op::Retry | Op::CloseOnRetry)
    }

    fn run(&self, cx: &mut Self::Context, op: Op, policy: Policy) -> Report<u32> {
        cx.push((op, policy));
        let (result, conflicts) = match op {
            Op::Exhaust => (Err(LIMIT), 8),
            Op::Retry | Op::CloseOnRetry
                if policy
                    == Policy::max_attempts(1)
                        .unwrap()
                        .with_instruction_budget(policy.instruction_budget()) =>
            {
                (Err(LIMIT), 1)
            }
            Op::Retry => (Ok(42), 0),
            Op::Abort => (Err(Error::Aborted(7)), 0),
            Op::Read => (Ok(9), 0),
            Op::Closed | Op::CloseOnRetry => {
                return Report {
                    result: Err(Error::WouldBlock),
                    attempts: 0,
                    conflicts: 0,
                };
            }
            Op::Blocked => (Err(Error::WouldBlock), 0),
            Op::Panic => panic!("injected failure"),
        };
        Report {
            result,
            conflicts,
            attempts: conflicts.max(1),
        }
    }
}

struct Call<'a>(&'a Db, Op);

impl BoundCall<&Db> for Call<'_> {
    type Output = u64;

    fn prepare(self, store: &&Db) -> Result<Prepared<Op>, Error> {
        if !std::ptr::eq(self.0, *store) {
            return Err(Error::ForeignStore);
        }
        let bound = if self.1 == Op::Read { 0 } else { 3 };
        Ok(Prepared::new(self.1, bound, &[3, 2, 1]))
    }

    fn decode(output: u32) -> u64 {
        u64::from(output) + 1
    }
}

fn policy(limit: u32) -> Policy {
    Policy::max_attempts(limit).unwrap()
}

fn builder(db: &Db) -> RuntimeBuilder<&Db> {
    Runtime::builder(db)
        .participation(AdaptiveParticipation)
        .yield_hook(std::thread::yield_now)
        .delegation(MultiKeyDelegation)
        .max_delegates(2)
        .max_attempts(8)
}

#[test]
fn handback_keeps_the_member_role_and_retries_only_on_the_issuer() {
    let db = Db(4);
    let runtime = builder(&db).build().unwrap();
    let mut leader = runtime.worker().unwrap();
    let mut member = runtime.worker().unwrap();
    for worker in [&mut leader, &mut member] {
        for _ in 0..32 {
            assert_eq!(worker.run(Call(&db, Op::Exhaust)), Err(LIMIT));
        }
    }
    for (op, expected, attempts) in [
        (Op::Retry, Ok(43), 2),
        (Op::CloseOnRetry, Err(Error::WouldBlock), 1),
    ] {
        leader.context_mut().clear();
        member.context_mut().clear();
        std::thread::scope(|scope| {
            let job = scope.spawn(|| {
                handoff::hold_for_member();
                leader.run_report(Call(&db, Op::Retry)).unwrap()
            });
            handoff::wait_for(&runtime.group.lanes[0].0, 1);
            let (reply, role) = member.run_report(Call(&db, op)).unwrap();
            assert!(matches!(role, Role::Member(_)));
            assert_eq!(
                (reply.result, reply.attempts, reply.conflicts),
                (expected, attempts, 1)
            );
            let (own, role) = job.join().unwrap();
            assert!(matches!(role, Role::Leader(_)));
            assert_eq!((own.result, own.attempts, own.conflicts), (Ok(43), 2, 1));
        });
        assert!(!leader.last_not_started());
        assert!(member.last_not_started());
        assert_eq!(
            leader.context,
            [(Op::Retry, policy(1)), (Op::Retry, policy(7))]
        );
        assert_eq!(member.context, [(op, policy(1)), (op, policy(7))]);
        assert_eq!(member.run(Call(&db, Op::Read)), Ok(10));
        assert!(!member.last_not_started());
    }
}

#[test]
fn capacity_filter_preserves_history_and_the_direct_attempt_budget() {
    let db = Db(4);
    let runtime = builder(&db).build().unwrap();
    let mut worker = runtime.worker().unwrap();
    let packet = Call(&db, Op::Exhaust).prepare(&&db).unwrap();
    for _ in 0..32 {
        assert!(!worker.delegation_enabled());
        let (report, role) = worker.issue_prepared(packet, false);
        assert_eq!((report.result, role), (Err(LIMIT), Role::Solo));
    }
    assert!(worker.delegation_enabled());
    worker.context_mut().clear();
    let packet = Call(&db, Op::Retry).prepare(&&db).unwrap();
    for (allow, expected) in [(false, (1, 0)), (true, (2, 1))] {
        let (report, role) = worker.issue_prepared(packet, allow);
        assert_eq!((report.result, role), (Ok(42), Role::Solo));
        assert_eq!((report.attempts, report.conflicts), expected);
    }
    assert_eq!(
        *worker.context_mut(),
        [
            (Op::Retry, policy(8)),
            (Op::Retry, policy(1)),
            (Op::Retry, policy(7))
        ]
    );
}

#[test]
fn selector_observes_only_its_own_completions_including_reads_and_failures() {
    let db = Db(4);
    let runtime = builder(&db).build().unwrap();
    let mut worker = runtime.worker().unwrap();
    let other = runtime.worker().unwrap();
    for _ in 0..8 {
        assert_eq!(worker.run(Call(&db, Op::Exhaust)), Err(LIMIT));
    }
    for _ in 0..23 {
        assert_eq!(worker.run(Call(&db, Op::Read)), Ok(10));
    }
    assert_eq!(worker.run(Call(&Db(4), Op::Read)), Err(Error::ForeignStore));
    assert_eq!(worker.context.len(), 31);
    assert_eq!(worker.run(Call(&db, Op::Closed)), Err(Error::WouldBlock));
    assert!(!worker.delegation_enabled());
    assert_eq!(worker.run(Call(&db, Op::Abort)), Err(Error::Aborted(7)));
    assert!(worker.delegation_enabled());
    assert!(!other.delegation_enabled());

    let (report, role) = worker.run_report(Call(&db, Op::Retry)).unwrap();
    assert_eq!(role, Role::Solo);
    assert_eq!(report.result, Ok(43));
    assert_eq!((report.attempts, report.conflicts), (2, 1));
    assert_eq!(
        &worker.context[33..],
        &[(Op::Retry, policy(1)), (Op::Retry, policy(7))]
    );
    assert_eq!(worker.run(Call(&db, Op::Blocked)), Err(Error::WouldBlock));
    assert_eq!(worker.context.last(), Some(&(Op::Blocked, policy(1))));
    let (closed, role) = worker.run_report(Call(&db, Op::CloseOnRetry)).unwrap();
    assert_eq!(closed.result, Err(Error::WouldBlock));
    assert_eq!(
        (closed.attempts, closed.conflicts, role),
        (1, 1, Role::Solo)
    );
    for _ in 0..252 {
        assert_eq!(worker.run(Call(&db, Op::Read)), Ok(10));
    }
    assert_eq!(worker.context.last(), Some(&(Op::Read, policy(8))));
    assert!(worker.delegation_enabled());
    let (failed, _) = worker.run_report(Call(&db, Op::Abort)).unwrap();
    assert_eq!(failed.result, Err(Error::Aborted(7)));
    assert!(!worker.delegation_enabled());
    assert_eq!(worker.run(Call(&db, Op::Retry)), Ok(43));
    assert_eq!(worker.context.last(), Some(&(Op::Retry, policy(8))));
}

#[cfg(feature = "wait-timing")]
#[test]
fn eligibility_records_the_issuers_decision_before_retry_and_history_updates() {
    let db = Db(4);
    let runtime = builder(&db).build().unwrap();
    let mut worker = runtime.worker().unwrap();
    worker.set_reply_timing(false);
    assert!(!worker.last_call_eligible());
    for _ in 0..32 {
        assert_eq!(worker.run(Call(&db, Op::Exhaust)), Err(LIMIT));
    }
    assert!(worker.delegation_enabled());
    assert!(!worker.last_call_eligible());

    for keys in [&[][..], &[db.0][..]] {
        assert_eq!(worker.run(Call(&db, Op::Abort)), Err(Error::Aborted(7)));
        assert!(worker.last_call_eligible());
        let request = Prepared::new(Op::Retry, 1, keys);
        let (report, role) = worker.issue::<Call<'_>>(request);
        assert_eq!(
            (report.result, report.attempts, role),
            (Ok(43), 1, Role::Solo)
        );
        assert!(!worker.last_call_eligible());
        assert!(worker.delegation_enabled());
    }
}

#[test]
fn generated_adapter_keeps_all_candidates_and_uses_the_conflict_hint() {
    let db = Db(4);
    let runtime = builder(&db).build().unwrap();
    let adapter = &runtime.group.adapter;
    let request = Call(&db, Op::Retry).prepare(&&db).unwrap();
    assert_eq!(adapter.key(request), Some(1));
    let single = builder(&db)
        .delegation(SingleKeyDelegation)
        .build()
        .unwrap();
    let primary = &single.group.adapter;
    assert_eq!(primary.key(request), Some(1));
    assert_eq!(primary.alternate_keys(request), None);
    assert_eq!(adapter.alternate_keys(request), Some([1, 2, 3]));
    assert_eq!(
        adapter.conflict_key(&vec![(Op::Retry, policy(1))], request),
        Some(0)
    );
    assert_eq!(adapter.key(Prepared::new(Op::Retry, 1, &[])), None);
    assert_eq!(
        adapter.key(Prepared {
            write_bound: 0,
            ..request
        }),
        None
    );
}

#[test]
fn no_per_cell_lane_table_without_possible_delegation() {
    let db = Db(usize::MAX);
    for config in [
        Runtime::builder(&db).max_attempts(2).max_delegates(1),
        Runtime::builder(&db).max_attempts(1),
    ] {
        let runtime = config.build().unwrap();
        assert_eq!(runtime.group.lanes.len(), 1);
        let mut worker = runtime.worker().unwrap();
        assert_eq!(worker.run(Call(&db, Op::Read)), Ok(10));
    }
}

#[test]
fn runtime_resolves_the_yield_hook_at_build_time() {
    let db = Db(1);
    let implicit = Runtime::builder(&db).max_attempts(2).build();
    #[cfg(feature = "std")]
    assert!(implicit.unwrap().worker().unwrap().worker.can_delegate());
    #[cfg(not(feature = "std"))]
    assert_eq!(implicit.err(), Some(ConfigError::MissingYieldHook));

    let explicit = Runtime::builder(&db)
        .yield_hook(core::hint::spin_loop)
        .delegation(SingleKeyDelegation)
        .max_attempts(2)
        .build()
        .unwrap();
    assert!(explicit.worker().unwrap().worker.can_delegate());
}

#[test]
fn configuration_claim_reuse_and_poisoning() {
    let db = Db(4);
    assert_eq!(
        Runtime::builder(&db).build().err(),
        Some(ConfigError::Attempts)
    );
    for capacity in [0, 65_536, usize::MAX] {
        assert_eq!(
            Runtime::builder(&db)
                .max_attempts(2)
                .max_delegates(capacity)
                .build()
                .err(),
            Some(ConfigError::Delegates)
        );
    }
    assert_eq!(
        Runtime::builder(&db).max_attempts(0).build().err(),
        Some(ConfigError::Attempts)
    );
    assert_eq!(
        Runtime::builder(&Db(0)).max_attempts(2).build().err(),
        Some(ConfigError::Keys)
    );
    assert_eq!(
        builder(&Db(usize::MAX)).build().err(),
        Some(ConfigError::Capacity)
    );
    let runtime = Runtime::builder(&db)
        .max_attempts(8)
        .yield_hook(std::thread::yield_now)
        .build()
        .unwrap();
    assert_eq!(runtime.batch_layout(), BatchLayout::Bits8);
    assert_eq!(runtime.group.max_delegates, 255);
    let initial = runtime.allocated_bytes();
    let mut worker = runtime.worker().unwrap();
    #[cfg(feature = "std")]
    assert!(initial < runtime.allocated_bytes());
    #[cfg(not(feature = "std"))]
    assert_eq!(initial, runtime.allocated_bytes());
    assert_eq!(worker.id(), Some(0));
    for _ in 0..32 {
        assert_eq!(worker.run(Call(&db, Op::Exhaust)), Err(LIMIT));
    }
    assert!(worker.delegation_enabled());
    drop(worker);
    let mut worker = runtime.worker().unwrap();
    assert_eq!(worker.id(), Some(0));
    assert!(!worker.delegation_enabled());
    assert!(worker.context.is_empty());
    assert!(catch_unwind(AssertUnwindSafe(|| worker.run(Call(&db, Op::Panic)))).is_err());
    drop(worker);
    assert_eq!(runtime.worker().err(), Some(WorkerError::Poisoned));
}

#[test]
fn only_eligible_workers_split_the_budget_into_two_segments() {
    for capacity in [1, 2] {
        let db = Db(4);
        let runtime = builder(&db)
            .max_delegates(capacity)
            .instruction_budget(512)
            .build()
            .unwrap();
        let mut workers = (0..3)
            .map(|_| runtime.worker().unwrap())
            .collect::<Vec<_>>();
        for (i, worker) in workers.iter_mut().enumerate() {
            for _ in 0..32 {
                assert_eq!(worker.run(Call(&db, Op::Exhaust)), Err(LIMIT));
            }
            let active = capacity > 1 && i < capacity;
            assert_eq!(worker.delegation_enabled(), active);
            assert_eq!(worker.id(), (i < capacity).then_some(i));
            let (report, role) = worker.run_report(Call(&db, Op::Retry)).unwrap();
            assert_eq!(role, Role::Solo);
            assert_eq!(report.result, Ok(43));
            let expected = if active { vec![1, 7] } else { vec![8] };
            assert_eq!(report.attempts as usize, expected.len());
            assert_eq!(report.conflicts, u32::from(active));
            let expected = expected
                .into_iter()
                .map(|n| (Op::Retry, policy(n).with_instruction_budget(512)))
                .collect::<Vec<_>>();
            assert_eq!(&worker.context[32..], expected);
        }
    }
}
