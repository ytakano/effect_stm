use super::*;
use std::panic::{AssertUnwindSafe, catch_unwind};
use stm::ConflictReason;
use stm_backends::SsStmMultiCellDouble as Backend;

struct Db(usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Op {
    Read,
    Exhaust,
    Retry,
    Abort,
    Panic,
}

const LIMIT: Error = Error::RetryLimit {
    last: ConflictReason::Validation,
};

impl Store<Backend> for &Db {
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
        assert_eq!(cx.last(), Some(&(Op::Retry, policy(1))));
        Some(0)
    }

    fn run(&self, cx: &mut Self::Context, op: Op, policy: Policy) -> Report<u32> {
        cx.push((op, policy));
        let (result, conflicts) = match op {
            Op::Exhaust => (Err(LIMIT), 8),
            Op::Retry if policy == Policy::max_attempts(1).unwrap() => (Err(LIMIT), 1),
            Op::Retry => (Ok(42), 0),
            Op::Abort => (Err(Error::Aborted(7)), 0),
            Op::Read => (Ok(9), 0),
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

impl BoundCall<Backend, &Db> for Call<'_> {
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

fn builder() -> RuntimeBuilder<Backend, Uniform, MultiKeyK3> {
    Runtime::builder()
        .backend::<Backend>()
        .selector(Uniform)
        .delegation(MultiKeyK3)
        .workers(2)
        .max_attempts(8)
}

#[test]
fn selector_observes_only_its_own_completions_including_reads_and_failures() {
    let db = Db(4);
    let runtime = builder().build(&db).unwrap();
    let mut worker = runtime.worker(0).unwrap();
    let other = runtime.worker(1).unwrap();
    for _ in 0..8 {
        assert_eq!(worker.run(Call(&db, Op::Exhaust)), Err(LIMIT));
    }
    for _ in 0..23 {
        assert_eq!(worker.run(Call(&db, Op::Read)), Ok(10));
    }
    assert_eq!(worker.run(Call(&Db(4), Op::Read)), Err(Error::ForeignStore));
    assert_eq!(worker.context.len(), 31);
    assert!(!worker.delegation_enabled());
    assert_eq!(worker.run(Call(&db, Op::Abort)), Err(Error::Aborted(7)));
    assert!(worker.delegation_enabled());
    assert!(!other.delegation_enabled());

    let (report, role) = worker.run_report(Call(&db, Op::Retry)).unwrap();
    assert_eq!(role, Role::Solo);
    assert_eq!(report.result, Ok(43));
    assert_eq!((report.attempts, report.conflicts), (2, 1));
    assert_eq!(
        &worker.context[32..],
        &[(Op::Retry, policy(1)), (Op::Retry, policy(7))]
    );
    for _ in 0..254 {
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

#[test]
fn generated_adapter_keeps_all_candidates_and_uses_the_conflict_hint() {
    let db = Db(4);
    let runtime = builder().build(&db).unwrap();
    let adapter = &runtime.group.adapter;
    let request = Call(&db, Op::Retry).prepare(&&db).unwrap();
    assert_eq!(adapter.key(request), Some(1));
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
    for config in [builder().workers(1), builder().max_attempts(1)] {
        let runtime = config.build(&db).unwrap();
        assert_eq!(runtime.group.lanes.len(), 1);
        let mut worker = runtime.worker(0).unwrap();
        assert_eq!(worker.run(Call(&db, Op::Read)), Ok(10));
    }
}

#[test]
fn configuration_claim_reuse_and_poisoning() {
    let db = Db(4);
    assert_eq!(
        builder().workers(0).build(&db).err(),
        Some(ConfigError::Workers)
    );
    assert_eq!(
        builder().max_attempts(0).build(&db).err(),
        Some(ConfigError::Attempts)
    );
    assert_eq!(builder().build(&Db(0)).err(), Some(ConfigError::Keys));
    let runtime = builder().build(&db).unwrap();
    assert_eq!(runtime.worker(2).err(), Some(WorkerError::OutOfRange));
    let mut worker = runtime.worker(1).unwrap();
    assert_eq!(worker.id(), 1);
    assert_eq!(runtime.worker(1).err(), Some(WorkerError::InUse));
    assert_eq!(worker.run(Call(&db, Op::Read)), Ok(10));
    drop(worker);
    let mut worker = runtime.worker(1).unwrap();
    assert!(worker.context.is_empty());
    assert!(catch_unwind(AssertUnwindSafe(|| worker.run(Call(&db, Op::Panic)))).is_err());
    drop(worker);
    assert_eq!(runtime.worker(1).err(), Some(WorkerError::Poisoned));
    assert_eq!(runtime.worker(0).err(), Some(WorkerError::Poisoned));
}
