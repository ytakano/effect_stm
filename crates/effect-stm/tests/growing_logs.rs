//! End-to-end checks for worker-owned growing read and write logs.
#![cfg(all(feature = "ss-stm", feature = "alloc", feature = "version64"))]
#![forbid(unsafe_code)]

use effect_stm::{
    GrowingSsStm, LogGrowthError, LogLimits, LogSide,
    client::{ExecutionError, SetupError},
    prelude::*,
};

stm_module! {
    pub mod cells {
        pub shared { a: [u32; 258] = [0; 258] }
        pub transaction change(n: u32, fail: bool) -> u32 {
            for i in 0..bounded(n, 258) {
                write(a[i], read(a[i]) + 1);
            }
            if fail { abort(7); }
            read(a[0])
        }
        pub transaction reset(n: u32) -> u32 {
            for i in 0..bounded(n, 258) { write(a[i], 0); }
            n
        }
        pub transaction first() -> u32 { read(a[0]) }
        pub transaction staged() -> u32 {
            local { q: Queue<u32, 1> }
            check(q.is_empty());
            q.push_back(read(a[1]));
            write(a[0], q.pop_front() + 1);
            read(a[0])
        }
        pub transaction choice() -> u32 {
            write(a[0], 7);
            or_else({
                write(a[0], 99);
                write(a[1], read(a[2]));
                retry();
            }, { read(a[0]) + read(a[1]) })
        }
        pub transaction log_capacity() -> u32 { read(a[0]) }
    }
}

fn limits() -> LogLimits {
    LogLimits::new(1024, 1024, 1 << 20)
}

#[test]
fn both_sides_cross_multiple_blocks_and_reuse_without_publication_on_abort() {
    let db = cells::Stm::<GrowingSsStm>::new().unwrap();
    let mut worker = db.worker_with_log_growth::<1, 1>(limits()).unwrap();
    assert_eq!(worker.allocated_bytes(), 0);
    let one = worker.change(1, false);
    assert_eq!(one.result, Ok(1));
    assert_eq!(one.stats.allocated_bytes, 0);
    let aborted = worker.change(258, true);
    assert_eq!(
        aborted.result,
        Err(ExecutionError::Transaction(Failure::Stm(Fault::Aborted(7))))
    );
    let s = aborted.stats;
    assert_eq!((s.attempts, s.conflicts, s.resubmissions), (5, 0, 4));
    assert_eq!(
        (s.read_blocks, s.write_blocks, s.usage.reads, s.usage.writes),
        (2, 2, 258, 258)
    );
    assert!(s.peak_bytes > s.allocated_bytes);
    assert_eq!(worker.__log_capacity(), (513, 513));
    let warm = worker.change(258, false);
    assert_eq!(warm.result, Ok(2));
    assert_eq!(warm.stats.resubmissions, 0);
    assert_eq!(warm.stats.allocated_bytes, s.allocated_bytes);
    worker.release_log_blocks();
    assert_eq!(worker.__log_capacity(), (1, 1));
    assert_eq!(worker.allocated_bytes(), 0);
    assert_eq!(worker.first().result, Ok(2));
    drop(worker);
    let values = db.into_values().a;
    assert_eq!(values[0], 2);
    assert!(values[1..].iter().all(|v| *v == 1));
}

#[test]
fn validate_limits_and_bound_resubmissions() {
    let db = cells::Stm::<GrowingSsStm>::new().unwrap();
    assert!(matches!(
        db.worker_with_log_growth::<2, 1>(LogLimits::new(1, 1, 10000)),
        Err(SetupError::Logs(LogGrowthError::InvalidLimits))
    ));
    assert!(matches!(
        db.worker_with_log_growth::<0, 0>(LogLimits::new(1, 1, 0)),
        Err(SetupError::Logs(LogGrowthError::ByteLimit))
    ));
    for (max_blocks, max_resubmissions, max_bytes, expected) in [
        (0, 5, 100000, LogGrowthError::BlockLimit),
        (5, 0, 100000, LogGrowthError::ResubmissionLimit),
        (5, 5, 1024, LogGrowthError::ByteLimit),
    ] {
        let mut worker = db
            .worker_with_log_growth::<1, 1>(LogLimits {
                max_blocks,
                max_resubmissions,
                max_bytes,
                ..limits()
            })
            .unwrap();
        let r = worker.change(2, false);
        assert_eq!(r.result, Err(ExecutionError::Logs(LogSide::Read, expected)));
        assert_eq!((r.stats.attempts, r.stats.resubmissions), (1, 0));
        assert_eq!(worker.first().result, Ok(0));
    }
    let mut worker = db
        .worker_with_log_growth::<0, 0>(LogLimits::new(1, 1, 1 << 16))
        .unwrap();
    let write = worker.reset(2);
    assert_eq!(
        write.result,
        Err(ExecutionError::Transaction(Failure::Stm(Fault::WriteFull)))
    );
    assert_eq!((write.stats.read_blocks, write.stats.write_blocks), (0, 1));
    assert_eq!(worker.first().stats.read_blocks, 1);
    assert_eq!(
        worker.change(2, false).result,
        Err(ExecutionError::Transaction(Failure::Stm(Fault::ReadFull)))
    );
    assert_eq!(worker.first().result, Ok(0));
}

#[test]
fn local_and_branch_scratch_restart_on_growth_and_keep_pre_rollback_peaks() {
    let db = cells::builder()
        .log_growth::<0, 0>(limits())
        .build()
        .unwrap();
    let mut w = db.worker().unwrap();
    let staged = w.staged();
    assert_eq!(staged.result, Ok(1));
    assert_eq!(staged.stats.resubmissions, 2);
    w.release_log_blocks();
    let choice = w.choice();
    assert_eq!(choice.result, Ok(7));
    assert_eq!(
        (choice.stats.usage.reads, choice.stats.usage.writes),
        (2, 2)
    );
    assert_eq!(w.log_capacity().result, Ok(7));
    assert_eq!(w.__log_capacity(), (256, 256));
}

#[test]
fn a_plain_run_honors_instruction_budget_and_never_grows() {
    let db = cells::Stm::<GrowingSsStm>::new().unwrap();
    let mut cx = cells::Context::<GrowingSsStm, 1, 1>::new();
    let policy = Policy::max_attempts(2).unwrap();
    let call = cells::change::bind(&db, 2, false).unwrap();
    let report = call.run(&mut cx, policy.with_instruction_budget(0));
    assert_eq!(report.result, Err(Failure::Stm(Fault::Budget)));
    assert_eq!(report.attempts, 1);
    let report = cells::change::bind(&db, 2, false)
        .unwrap()
        .run(&mut cx, policy.with_instruction_budget(cells::change::K));
    assert_eq!(report.result, Err(Failure::Stm(Fault::ReadFull)));
    assert_eq!(db.into_values().a, [0; 258]);
}
