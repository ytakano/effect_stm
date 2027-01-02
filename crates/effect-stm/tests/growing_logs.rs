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

stm_module! {
    pub mod graph {
        pub shared { #[growable] items: Deque<u64, 64> }
        pub transaction push(n: u64) -> u32 { items.push_back(n); items.len() }
        pub transaction fetch(i: u32) -> u64 { read(items[i]) }
        pub transaction take_if(i: u32, n: u64) -> u64 {
            let old = read(items[i]);
            check(old == n);
            write(items[i], n + 1u64);
            old
        }
    }
}

#[test]
fn segmented_log_growth_and_pool_growth_have_separate_counts() {
    let db = graph::builder()
        .log_growth::<0, 0>(limits())
        .without_version_groups()
        .build()
        .unwrap();
    let mut w = db.worker().unwrap();
    let first = w.push(5);
    assert_eq!(first.result.unwrap(), 1);
    assert_eq!(
        (
            first.stats.read_growths,
            first.stats.write_growths,
            first.stats.segment_resubmissions
        ),
        (1, 1, 1)
    );
    assert_eq!(first.stats.attempts, 4);
    assert_eq!(first.stats.segments_added, 1);
    assert!(first.stats.management_attempts > 0);
    assert_eq!(first.stats.management_conflicts, 0);
    for n in 2..=64 {
        assert_eq!(w.push(n).result.unwrap(), n as u32);
    }
    w.release_log_blocks();
    let last = w.fetch(63);
    assert_eq!(last.result.unwrap(), 64);
    assert_eq!((last.stats.read_growths, last.stats.write_growths), (1, 0));
    assert_eq!(w.take_if(63, 64).result.unwrap(), 64);
    assert_eq!(w.fetch(63).result.unwrap(), 65);
}

#[cfg(feature = "version-groups")]
#[test]
fn logical_words_of_one_version_group_use_independent_entries() {
    let owner = graph::builder()
        .log_growth::<0, 1>(limits())
        .version_groups()
        .build()
        .unwrap();
    let mut w = owner.worker().unwrap();
    w.push(5).result.unwrap();
    let got = w.take_if(0, 5);
    assert_eq!(got.result.unwrap(), 5);
    assert!(got.stats.usage.groups < got.stats.usage.reads);
    assert_eq!((got.stats.usage.writes, got.stats.usage.locks), (2, 1));
    assert_eq!(w.fetch(0).result.unwrap(), 6);
}

// Use the same segmented shape and local update as the #47 graph fixture.
stm_module! {
    pub mod sites {
        pub struct Site { state: u32, peer: u32 }
        pub shared {
            #[growable(initial = 4)]
            blocks: Deque<[Site; 256], 4096>,
        }
        pub transaction append(n: u32) -> u32 {
            blocks.push_back([Site { state: n, peer: n }; 256]);
            blocks.len()
        }
        pub transaction remove() -> u32 { blocks.pop_back(); blocks.len() }
        pub transaction connect(i: u32, j: u32) -> bool {
            write(blocks[i / 256][i % 256].peer, j);
            write(blocks[j / 256][j % 256].peer, i);
            true
        }
        pub transaction scan(i: u32, n: u32) -> u32 {
            local { sum: u32 = 0 }
            for offset in 0..bounded(n, 512) {
                let j = i + offset;
                sum = sum + read(blocks[j / 256][j % 256].peer);
            }
            sum
        }
    }
}

#[test]
fn graph_worker_crosses_segments_then_reuses_logs_after_trim_and_republication() {
    use effect_stm::alloc::{Spare, TrimOutcome};
    let db = sites::builder()
        .log_growth::<16, 4>(limits())
        .build()
        .unwrap();
    let mut w = db.worker().unwrap();
    let last = sites::PER_SEGMENT;
    for i in 0..=last {
        assert_eq!(w.append(0).result.unwrap(), i + 1);
    }
    let boundary = last * 256;
    w.release_log_blocks();
    assert!(w.connect(boundary - 1, boundary).result.unwrap());
    assert_eq!(w.allocated_bytes(), 0);
    let scan = w.scan(boundary - 256, 512);
    assert_eq!(scan.result.unwrap(), 2 * boundary - 1);
    assert!(scan.stats.usage.reads >= 512);
    assert!(scan.stats.read_blocks >= 2);
    assert_eq!(w.remove().result.unwrap(), last);
    let manager = db.store().management();
    let p = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let mut trim = manager.trim_manager::<42, 12>(p, 2).unwrap();
    assert!(matches!(
        manager.try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Removed { id: 1, .. })
    ));
    let republished = w.append(3);
    assert_eq!(republished.result.unwrap(), last + 1);
    assert_eq!(republished.stats.segments_added, 1);
    let warm = w.scan(boundary - 256, 512);
    assert_eq!(warm.result.unwrap(), boundary + 3 * 256);
    assert_eq!(warm.stats.resubmissions, 0);
}

#[cfg(feature = "std")]
#[test]
fn delegated_recheck_expands_then_releases_wait_registration() {
    use effect_stm::LogDelegation::*;
    use std::task::{Context, Poll, Waker};
    for mode in [CommonCapacity, ActualCapacity] {
        let db = graph::builder()
            .delegation(2)
            .log_growth::<1, 0>(limits())
            .log_delegation(mode)
            .waiters(1)
            .build()
            .unwrap();
        let mut other = db.worker().unwrap();
        other.push(42).result.unwrap();
        let mut w = db.worker().unwrap();
        let mut context = Context::from_waker(Waker::noop());
        {
            let mut future = std::pin::pin!(w.wait_async().take_if(0, 43));
            for _ in 0..4 {
                assert!(future.as_mut().poll(&mut context).is_pending());
            }
            assert_eq!(other.take_if(0, 42).result.unwrap(), 42);
            let mut done = false;
            for _ in 0..8 {
                if let Poll::Ready(r) = future.as_mut().poll(&mut context) {
                    assert_eq!(r.result.unwrap(), 43);
                    assert_eq!((r.stats.read_growths, r.stats.write_growths), (1, 1));
                    assert!(r.stats.condition_resubmissions >= 2);
                    done = true;
                    break;
                }
            }
            assert!(done);
        }
        assert_eq!(w.wait().take_if(0, 44).result.unwrap(), 44);
        assert_eq!(other.fetch(0).result.unwrap(), 45);
    }
}

#[cfg(feature = "std")]
#[test]
fn cancel_or_close_after_allocating_never_replays_the_pending_write() {
    use effect_stm::{LogDelegation, WaitError};
    use std::task::{Context, Poll, Waker};
    for mode in [LogDelegation::CommonCapacity, LogDelegation::ActualCapacity] {
        let db = graph::builder()
            .waiters(1)
            .log_growth::<0, 0>(limits())
            .delegation(2)
            .log_delegation(mode)
            .build()
            .unwrap();
        let mut w = db.worker().unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        {
            let mut cancelled = std::pin::pin!(w.wait_async().push(99));
            assert!(cancelled.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(w.log_capacity(), (256, 0));
        assert_eq!(db.store().management().storage_info().unwrap().published, 0);
        let inserted = w.push(42);
        assert_eq!(inserted.result.unwrap(), 1);
        assert_eq!(inserted.stats.read_growths, 0);
        w.release_log_blocks();
        {
            let mut pending = std::pin::pin!(w.wait_async().take_if(0, 42));
            assert!(pending.as_mut().poll(&mut cx).is_pending());
            db.store().close_waiters();
            let Poll::Ready(r) = pending.as_mut().poll(&mut cx) else {
                panic!()
            };
            assert!(matches!(
                r.result,
                Err(ExecutionError::Wait(WaitError::Maintenance))
            ));
            assert_eq!(
                (
                    r.stats.read_growths,
                    r.stats.resubmissions,
                    r.stats.attempts
                ),
                (1, 0, 1)
            );
        }
        drop(w);
        assert!(db.into_store().into_values().unwrap().items().eq([42]));
    }
}

#[cfg(feature = "std")]
#[test]
fn failure_after_a_wake_retires_the_registration_and_preserves_shared_data() {
    use std::task::{Context, Poll, Waker};
    let db = graph::builder()
        .log_growth::<32, 0>(LogLimits {
            max_blocks: 0,
            ..limits()
        })
        .waiters(1)
        .build()
        .unwrap();
    let mut w = db.worker().unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    let mut other = effect_stm::logs::Worker::<_, 32, 32>::direct(db.store(), limits()).unwrap();
    let push = graph::push::bind(db.store(), 7);
    assert_eq!(
        effect_stm::logs::block_on(other.run(push, graph::push::K, None))
            .result
            .unwrap(),
        1
    );
    {
        let mut pending = std::pin::pin!(w.wait_async().take_if(0, 8));
        assert!(pending.as_mut().poll(&mut cx).is_pending());
        let take = graph::take_if::bind(db.store(), 0, 7);
        assert_eq!(
            effect_stm::logs::block_on(other.run(take, graph::take_if::K, None))
                .result
                .unwrap(),
            7
        );
        let Poll::Ready(report) = pending.as_mut().poll(&mut cx) else {
            panic!()
        };
        assert!(matches!(
            report.result,
            Err(ExecutionError::Logs(
                LogSide::Write,
                LogGrowthError::BlockLimit
            ))
        ));
        assert_eq!(
            (
                report.stats.condition_resubmissions,
                report.stats.resubmissions
            ),
            (2, 0)
        );
    }
    assert_eq!(w.fetch(0).result.unwrap(), 8);
    {
        let mut again = std::pin::pin!(w.wait_async().take_if(0, 10));
        assert!(again.as_mut().poll(&mut cx).is_pending());
    }
    assert_eq!(w.fetch(0).result.unwrap(), 8);
}
