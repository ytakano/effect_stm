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

#[cfg(feature = "alloc")]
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

#[cfg(feature = "alloc")]
fn grow() {
    use ledger::alloc::{GrowthPolicy, GrowthStatus, Host, Manager};
    let builder = journal::Stm::<SsStm>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let db = builder.budget(budget).new().unwrap();
    let mut manager = Manager::<SsStm>::new(Policy::max_attempts(3).unwrap()).unwrap();
    let growth = GrowthPolicy {
        max_additions: 1,
        max_resubmissions: 1,
    };
    let call = journal::append::bind(&db, 42).unwrap();
    #[cfg(feature = "std")]
    {
        let runtime = ledger::delegation::Runtime::builder(&db)
            .max_attempts(3)
            .instruction_budget(journal::append::K)
            .build()
            .unwrap();
        let mut worker = runtime.worker().unwrap();
        let run = worker.run_with_growth(call, &mut manager, growth).unwrap();
        assert!(matches!(run.status, GrowthStatus::Complete));
        assert_eq!(run.user.result, Ok(1));
    }
    #[cfg(not(feature = "std"))]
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

fn main() {
    #[cfg(feature = "alloc")]
    grow();
    let db = jobs::Stm::<SsStm>::new().unwrap();
    let mut cx = jobs::Context::<SsStm>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let put = jobs::put::bind(&db, 41).unwrap();
    assert_eq!(put.run(&mut cx, policy).result, Ok(1));
    assert_eq!(
        jobs::take::bind(&db).unwrap().run(&mut cx, policy).result,
        Ok(41)
    );

    #[cfg(feature = "std")]
    {
        use ledger::{WaitPolicy, WaitPoll, delegation::Runtime, host::HostWait};

        let runtime = Runtime::builder(&db).max_attempts(3).build().unwrap();
        let mut worker = runtime.worker().unwrap();
        assert_eq!(worker.run(put).unwrap(), 1);
        assert_eq!(worker.run(jobs::take::bind(&db).unwrap()).unwrap(), 41);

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
