#![forbid(unsafe_code)]

use ledger::prelude::*;

stm_module! {
    pub mod jobs {
        pub shared { queue: Queue<u32, 8> }
        pub transaction take() -> u32 {
            check(queue.len() > 0);
            queue.pop_front()
        }
        pub transaction put(value: u32) -> u32 {
            queue.push_back(value);
            queue.len()
        }
    }
}

#[cfg(any(feature = "alloc", feature = "delegation", feature = "std"))]
stm_module! {
    pub mod journal {
        pub shared {
            #[growable]
            events: List<u32, 65>,
        }
        pub transaction append(id: u32) -> u32 {
            events.push_back(id);
            events.len()
        }
    }
}

#[cfg(any(feature = "alloc", feature = "delegation", feature = "std"))]
fn grow() {
    use ledger::alloc::{GrowthPolicy, GrowthStatus, Host, Manager};
    let db = journal::new().unwrap();
    assert_eq!(db.worker().unwrap().append(7).unwrap(), 1);
    assert!(db.into_values().unwrap().events().eq([7]));

    let builder = journal::Stm::<SsStm>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let db = builder.budget(budget).new().unwrap();
    let mut manager = Manager::<SsStm>::new(Policy::max_attempts(3).unwrap()).unwrap();
    let growth = GrowthPolicy {
        max_additions: 1,
        max_resubmissions: 1,
    };
    let call = journal::append::bind(&db, 42).unwrap();
    #[cfg(any(feature = "delegation", feature = "std"))]
    {
        let runtime = ledger::delegation::Runtime::builder(&db)
            .max_attempts(3)
            .yield_hook(std::thread::yield_now)
            .instruction_budget(journal::append::K)
            .build()
            .unwrap();
        let mut worker = runtime.worker().unwrap();
        let run = worker.run_with_growth(call, &mut manager, growth).unwrap();
        assert!(matches!(run.status, GrowthStatus::Complete));
        assert_eq!((run.additions, run.resubmissions), (1, 1));
        assert_eq!(run.user.result, Ok(1));
    }
    #[cfg(not(any(feature = "delegation", feature = "std")))]
    {
        let mut cx = journal::Context::<SsStm>::new();
        let policy = Policy::max_attempts(3)
            .unwrap()
            .with_instruction_budget(journal::append::K);
        let run = ledger::alloc::run_with_growth(call, &mut cx, policy, &mut manager, growth);
        assert!(matches!(run.status, GrowthStatus::Complete));
        assert_eq!(run.user.result, Ok(1));
    }
    assert!(db.into_values().unwrap().events().eq([42]));
}

stm_module! {
    pub mod totals {
        pub shared { amount: u64 = 0 }
        pub transaction add(n:u64) -> u64 {
            write(amount, read(amount) + n);
            read(amount)
        }
    }
}

fn check_write_position() {
    use ledger::{Attempt, backends::SsStmWithCounters as B};

    let db = B::init([3, 7]);
    let mut scratch = B::scratch::<2, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(3));
    assert_eq!(tx.read(1), Ok(7));
    let mut cursor = 1;
    let mut last = usize::MAX;
    assert_eq!(tx.read_revisit_at(1, &mut cursor, &mut last), Ok(7));
    tx.write_revisit(1, 8, last).unwrap();
    tx.commit().unwrap();
    // The default build probes the matching entry directly. The explicit
    // feature set without ss-ordered searches from the start of the log.
    let scans = B::scan_details(&scratch).unwrap();
    let expected = if cfg!(feature = "default") {
        (1, 1)
    } else {
        (0, 2)
    };
    assert_eq!((scans.position_hits, scans.link.entries), expected);
    assert_eq!(B::into_values(db), [3, 8]);
}

fn main() {
    check_write_position();
    let inferred: ledger::DefaultStm<totals::Initial> = totals::new().unwrap();
    let _: &ledger::GroupedStm<totals::Initial> = &inferred;
    let plain: totals::Stm<SsStm> = totals::new_ungrouped().unwrap();
    let amount = u64::from(u32::MAX) + 1;
    assert_eq!(inferred.worker().add(amount), Ok(amount));
    assert_eq!(plain.worker().add(amount), Ok(amount));
    assert_eq!(SsStm::ID, "ss-stm-64");
    assert_eq!(ledger::backends::SsStmWide::ID, SsStm::ID);
    #[cfg(any(feature = "alloc", feature = "delegation", feature = "std"))]
    grow();
    let db = jobs::new().unwrap();
    let mut worker = db.worker();
    assert_eq!(worker.take(), Err(Failure::Stm(Fault::WouldBlock)));
    assert_eq!(worker.put(42), Ok(1));
    assert_eq!(worker.take(), Ok(42));
    let mut cx = jobs::Context::<SsStm>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let put = jobs::put::bind(&db, 41).unwrap();
    assert_eq!(put.run(&mut cx, policy).result, Ok(1));
    assert_eq!(
        jobs::take::bind(&db).unwrap().run(&mut cx, policy).result,
        Ok(41)
    );

    #[cfg(any(feature = "delegation", feature = "std"))]
    {
        let builder = || {
            ledger::delegation::Runtime::builder(&db)
                .max_delegates(2)
                .max_attempts(3)
        };
        #[cfg(not(feature = "std"))]
        assert_eq!(
            builder().build().err(),
            Some(ledger::delegation::ConfigError::MissingYieldHook)
        );
        #[cfg(not(feature = "std"))]
        let runtime = builder()
            .yield_hook(std::thread::yield_now)
            .build()
            .unwrap();
        #[cfg(feature = "std")]
        let runtime = builder().build().unwrap();
        let before = runtime.allocated_bytes();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut worker = runtime.worker().unwrap();
                assert_eq!(worker.run(put).unwrap(), 1);
                assert_eq!(worker.run(jobs::take::bind(&db).unwrap()).unwrap(), 41);
            });
        });
        // Feature unification with a host dependency would enable lazy allocation.
        assert_eq!(runtime.allocated_bytes() > before, cfg!(feature = "std"));
    }

    #[cfg(feature = "std")]
    {
        use ledger::{WaitPolicy, WaitPoll, host::HostWait};
        let service = jobs::builder().waiters(1).delegation(2).build().unwrap();
        let mut worker = service.worker().unwrap();
        assert_eq!(worker.put(21).unwrap(), 1);
        assert_eq!(worker.wait().take().unwrap(), 21);

        let db = jobs::Stm::<SsStm>::new()
            .unwrap()
            .with_waiters(HostWait::with_capacity(1).unwrap());
        let mut reader = jobs::Context::<SsStm>::new();
        let call = jobs::take::bind(&db).unwrap();
        let WaitPoll::Pending(pending) =
            call.poll(&mut reader, policy, WaitPolicy::max_resubmissions(2))
        else {
            panic!("the empty queue should suspend the reader");
        };
        assert_eq!(
            jobs::put::bind(&db, 42)
                .unwrap()
                .run(&mut cx, policy)
                .result,
            Ok(1)
        );
        let WaitPoll::Ready(report) = pending.resume() else {
            panic!("the write should wake the reader");
        };
        assert_eq!(report.last.unwrap().result, Ok(42));
    }
}
