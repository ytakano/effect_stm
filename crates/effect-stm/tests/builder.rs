#![forbid(unsafe_code)]
#![cfg(all(feature = "ss-stm", feature = "alloc"))]

use effect_stm::{
    alloc::{GrowthError, GrowthStatus, Host, InitError},
    client::{ExecutionError, SetupError},
    containers::Symbols,
    prelude::*,
};

#[cfg(any(feature = "version64", not(feature = "version32")))]
type DefaultBackend = SsStm;
#[cfg(all(feature = "version32", not(feature = "version64")))]
type DefaultBackend = SsStm32;

stm_module! {
    pub mod journal {
        pub shared {
            count: u32 = 0,
            #[growable]
            events: List<u32, 65>,
        }
        pub transaction append(id: u32) -> u32 {
            write(count, read(count) + 1);
            events.push_back(id);
            read(count)
        }
        pub transaction take() -> u32 {
            check(events.len() > 0);
            events.pop_front()
        }
        pub transaction count_entries() -> u32 { read(count) }
    }
}

#[test]
fn automatic_growth_preserves_bound_calls_and_discards_partial_writes() {
    let db = journal::new().unwrap();
    let call = journal::append::bind(&db, 10).unwrap();
    let mut cx = journal::Context::<DefaultBackend>::new();
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(journal::append::K);
    assert_eq!(
        call.run(&mut cx, policy).result,
        Err(Failure::PoolExhausted)
    );

    let mut worker = db.worker().unwrap();
    assert_eq!(worker.count_entries().unwrap(), 0);
    for i in 0..65 {
        assert_eq!(worker.append(i).unwrap(), i + 1);
    }
    assert_eq!(
        db.management().storage_info().unwrap().published,
        journal::SEGMENTS
    );
    assert!(matches!(
        worker.append(65),
        Err(ExecutionError::Transaction(Failure::Full))
    ));
    assert_eq!(worker.count_entries().unwrap(), 65);
    assert_eq!(worker.take().unwrap(), 0);
    assert_eq!(worker.append(65).unwrap(), 66);
    let values = db.into_values().unwrap();
    assert_eq!(values.count, 66);
    assert!(values.events().eq(1..=65));
}

#[test]
fn explicit_budget_rejects_setup_or_the_first_addition() {
    let bytes = journal::Stm::<DefaultBackend>::hosted(Host)
        .initial_bytes()
        .unwrap();
    assert!(matches!(
        journal::builder().memory_budget(bytes - 1).build(),
        Err(SetupError::Init(InitError::Budget))
    ));
    let db = journal::builder()
        .memory_budget(bytes)
        .with_initial(journal::Initial { count: 5 })
        .unwrap();
    let mut worker = db.worker().unwrap();
    assert!(matches!(
        worker.append(7),
        Err(ExecutionError::Growth(GrowthStatus::Reserve(
            GrowthError::ByteBudget
        )))
    ));
    assert_eq!(worker.count_entries().unwrap(), 5);
    assert_eq!(db.management().storage_info().unwrap().published, 0);
    assert!(db.into_values().unwrap().events().eq([]));
}

stm_module! {
    pub mod names {
        pub shared {
            required: u32,
            #[growable]
            registered: Set<SymbolId, 2>,
        }
        pub transaction register(id: SymbolId) -> bool { registered.insert(id) }
    }
}

#[test]
fn required_initials_and_symbol_table_survive_both_entry_points() {
    let table = Symbols::new(["a"]).unwrap();
    let foreign = Symbols::new(["a"]).unwrap();
    for db in [
        names::with_initial(names::Initial { required: 7 }, &table).unwrap(),
        names::builder()
            .build(names::Initial { required: 7 }, &table)
            .unwrap(),
    ] {
        let mut worker = db.worker().unwrap();
        assert!(matches!(
            worker.register(foreign.id("a").unwrap()),
            Err(ExecutionError::Transaction(Failure::Invalid))
        ));
        assert_eq!(db.management().storage_info().unwrap().published, 0);
        assert!(worker.register(table.id("a").unwrap()).unwrap());
        let values = db.into_values().unwrap();
        assert_eq!(values.required, 7);
        assert_eq!(values.registered().len(), 1);
    }
}

#[cfg(feature = "std")]
mod waiting {
    use super::*;
    use effect_stm::{WaitError, WaitInitError, dispatch::AsyncWaitStore, host::HostWait};
    use std::{
        pin::pin,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        task::{Context, Poll, Wake, Waker},
    };

    #[derive(Default)]
    struct Signal(AtomicBool);

    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    stm_module! {
        pub mod jobs {
            pub shared { pending: Queue<u32, 1> }
            pub transaction put(id: u32) -> u32 {
                pending.push_back(id);
                pending.len()
            }
            pub transaction take() -> u32 {
                check(pending.len() > 0);
                pending.pop_front()
            }
            pub transaction pop() -> u32 { pending.pop_front() }
            pub transaction wait() -> u32 { pending.len() }
            pub transaction wait_async() -> u32 { pending.len() }
        }
    }

    #[test]
    fn unguarded_pop_never_needs_a_wait_slot() {
        let db = jobs::builder().waiters(1).build().unwrap();
        let mut reader = db.worker();
        let mut worker = db.worker();
        let mut cx = Context::from_waker(Waker::noop());
        {
            // Occupy the only slot with a transaction that does use check.
            let mut guarded = pin!(reader.wait_async().take());
            assert!(guarded.as_mut().poll(&mut cx).is_pending());

            let empty = Err(ExecutionError::Transaction(Failure::Empty));
            assert_eq!(worker.wait().pop(), empty);
            assert_eq!(
                pin!(worker.wait_async().pop()).as_mut().poll(&mut cx),
                Poll::Ready(empty)
            );
            assert_eq!(worker.wait().put(42), Ok(1));
            assert_eq!(worker.wait().pop(), Ok(42));
        }
        assert!(db.into_values().pending().eq([]));
    }

    #[test]
    fn waiter_buffers_match_the_selected_notification_policy() {
        for slots in [1, 33] {
            let fixed = jobs::builder().waiters(slots).build().unwrap();
            let growing = journal::builder().waiters(slots).build().unwrap();
            let buckets = jobs::FIXED_CELLS.next_power_of_two();
            assert_eq!(fixed.wait_buckets(), buckets);
            assert_eq!(growing.wait_buckets(), 0);
            let bytes = |n| {
                HostWait::with_reader_budget(slots, n)
                    .unwrap()
                    .reserved_bytes()
            };
            assert_eq!(fixed.registry().port().reserved_bytes(), bytes(buckets));
            assert_eq!(growing.registry().port().reserved_bytes(), bytes(0));
        }
    }

    #[test]
    fn fixed_worker_preserves_immediate_calls_and_reuses_a_cancelled_slot() {
        assert!(matches!(
            jobs::builder().waiters(0).build(),
            Err(SetupError::Wait(WaitInitError::ZeroCapacity))
        ));
        assert_eq!(jobs::builder().build().unwrap().worker().wait(), Ok(0));
        for db in [
            jobs::builder().waiters(1).build().unwrap(),
            jobs::new()
                .unwrap()
                .try_with_waiters(HostWait::with_capacity(1).unwrap())
                .unwrap(),
        ] {
            assert_eq!(db.wait_capacity(), 1);
            let mut scratch = jobs::Context::<DefaultBackend>::new();
            let policy = Policy::max_attempts(1).unwrap();
            assert_eq!(
                jobs::wait::bind(&db)
                    .unwrap()
                    .run(&mut scratch, policy)
                    .result,
                Ok(0)
            );
            let mut reader = db.worker();
            let mut writer = db.worker();
            assert_eq!(
                reader.take(),
                Err(ExecutionError::Transaction(Failure::Stm(Fault::WouldBlock)))
            );
            let signal = Arc::new(Signal::default());
            let waker = Waker::from(signal.clone());
            let mut cx = Context::from_waker(&waker);
            {
                let mut first = pin!(reader.wait_async().take());
                assert!(first.as_mut().poll(&mut cx).is_pending());
                assert_eq!(
                    writer.wait().take(),
                    Err(ExecutionError::Wait(WaitError::WaiterFull))
                );
            }
            {
                let mut next = pin!(reader.wait_async().take());
                assert!(next.as_mut().poll(&mut cx).is_pending());
                assert!(!signal.0.load(Ordering::SeqCst));
                assert_eq!(writer.put(42), Ok(1));
                assert!(signal.0.load(Ordering::SeqCst));
                assert_eq!(writer.wait().wait(), Ok(1));
                assert_eq!(next.as_mut().poll(&mut cx), Poll::Ready(Ok(42)));
            }
            assert_eq!(reader.wait().wait_async(), Ok(0));
            assert_eq!(writer.put(17), Ok(1));
            assert_eq!(reader.wait().take(), Ok(17));
            assert!(db.into_values().pending().eq([]));
        }
    }

    #[test]
    fn waiters_keep_the_byte_limit_and_growth_failure_does_not_commit() {
        let bytes = journal::Stm::<DefaultBackend>::hosted(Host)
            .initial_bytes()
            .unwrap();
        let db = journal::builder()
            .memory_budget(bytes)
            .waiters(1)
            .build()
            .unwrap();
        let mut worker = db.worker().unwrap();
        assert!(matches!(
            worker.wait().append(1),
            Err(ExecutionError::Growth(GrowthStatus::Reserve(
                GrowthError::ByteBudget
            )))
        ));
        assert_eq!(worker.count_entries().unwrap(), 0);
        assert_eq!(db.management().storage_info().unwrap().published, 0);
    }

    #[test]
    fn growth_and_condition_resubmission_use_the_same_store() {
        let budget = journal::Stm::<DefaultBackend>::hosted(Host)
            .maximum_bytes()
            .unwrap();
        for db in [
            journal::builder()
                .waiters(1)
                .memory_budget(budget)
                .build()
                .unwrap(),
            journal::builder()
                .memory_budget(budget)
                .waiters(1)
                .build()
                .unwrap(),
        ] {
            let mut reader = db.worker().unwrap();
            let mut writer = db.worker().unwrap();
            let mut cx = Context::from_waker(Waker::noop());
            {
                let mut take = pin!(reader.wait_async().take());
                assert!(take.as_mut().poll(&mut cx).is_pending());
                let mut append = pin!(writer.wait_async().append(23));
                assert!(append.as_mut().poll(&mut cx).is_pending());
                assert_eq!(db.management().storage_info().unwrap().published, 1);
                assert!(matches!(append.as_mut().poll(&mut cx), Poll::Ready(Ok(1))));
                assert!(matches!(take.as_mut().poll(&mut cx), Poll::Ready(Ok(23))));
            }
            assert_eq!(writer.wait().append(24).unwrap(), 2);
            assert_eq!(reader.wait().take().unwrap(), 24);
            assert_eq!(db.into_values().unwrap().count, 2);
        }
    }
}
