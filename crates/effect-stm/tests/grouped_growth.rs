#![cfg(all(feature = "version-groups", feature = "alloc"))]
#![forbid(unsafe_code)]

use effect_stm::{
    GroupedStm,
    alloc::{GrowthError, GrowthStatus, Host, InitError},
    client::{ExecutionError, SetupError},
    containers::Symbols,
    dispatch::AsyncStore,
    prelude::*,
    spi::VersionGroups,
};
use stm_backends::{GroupedSsStm, SsStm as Wide};

stm_module! {
    pub mod journal {
        pub shared {
            count: u32 = 0,
            last: u64 = 0,
            open: bool = true,
            #[growable]
            entries: List<u64, 65>,
        }
        pub transaction append(id: u64) -> u32 {
            write(count, read(count) + 1);
            write(last, id);
            entries.push_back(id);
            check(read(open));
            read(count)
        }
        pub transaction take() -> u64 {
            check(entries.len() > 0);
            entries.pop_front()
        }
        pub transaction start() -> u32 {
            write(open, true);
            read(count)
        }
    }
}

type Grouped = GroupedSsStm<journal::__VersionGroups>;
const ID: u64 = 0x1122_3344_5566_7788;

fn grouped(_: &impl AsyncStore<Backend = Grouped>) {}
fn ordinary(_: &impl AsyncStore<Backend = Wide>) {}

#[test]
fn growth_uses_the_same_default_for_all_constructors_and_can_opt_out() {
    fn plain(_: &impl AsyncStore<Backend = effect_stm::__DefaultBackend>) {}
    let db: effect_stm::DefaultStm<journal::Initial> = journal::new().unwrap();
    for db in [
        db,
        journal::with_initial(journal::Initial::default()).unwrap(),
        journal::builder().build().unwrap(),
    ] {
        #[cfg(any(feature = "version64", not(feature = "version32")))]
        grouped(&db);
        #[cfg(all(feature = "version32", not(feature = "version64")))]
        plain(&db);
        assert_eq!(db.worker().unwrap().append(ID).unwrap(), 1);
        assert!(db.into_values().unwrap().entries().eq([ID]));
    }
    for db in [
        journal::new_ungrouped().unwrap(),
        journal::with_initial_ungrouped(journal::Initial::default()).unwrap(),
        journal::builder()
            .version_groups()
            .without_version_groups()
            .build()
            .unwrap(),
    ] {
        plain(&db);
        assert_eq!(db.worker().unwrap().append(ID).unwrap(), 1);
        assert!(db.into_values().unwrap().entries().eq([ID]));
    }
}

#[test]
fn automatically_grow_across_segments_and_reuse_a_node_after_failure() {
    assert!(journal::__VersionGroups::FIXED.contains(&(2, 0)));
    assert_eq!(journal::__VersionGroups::NODE_HEADS[4], 3);
    let db: GroupedStm<journal::Initial> = journal::Stm::new_grouped().unwrap();
    grouped(&db);
    let mut worker = db.worker().unwrap();
    for i in 0..65 {
        assert_eq!(worker.append(ID + i).unwrap(), i as u32 + 1);
    }
    assert_eq!(db.management().storage_info().unwrap().published, 2);
    assert!(matches!(
        worker.append(0),
        Err(ExecutionError::Transaction(Failure::Full))
    ));
    assert_eq!(worker.take().unwrap(), ID);
    assert_eq!(worker.append(ID + 65).unwrap(), 66);
    let values = db.into_values().unwrap();
    assert_eq!((values.count, values.last), (66, ID + 65));
    assert!(values.entries().eq(ID + 1..=ID + 65));
}

#[test]
fn grouped_budget_and_initializers_preserve_rollback() {
    let bytes = journal::Stm::<Grouped>::hosted(Host)
        .initial_bytes()
        .unwrap();
    assert!(matches!(
        journal::builder()
            .memory_budget(bytes - 1)
            .version_groups()
            .build(),
        Err(SetupError::Init(InitError::Budget))
    ));
    let db: GroupedStm<journal::Initial> = journal::builder()
        .version_groups()
        .memory_budget(bytes)
        .with_initial(journal::Initial {
            count: 7,
            last: ID,
            open: true,
        })
        .unwrap();
    let mut worker = db.worker().unwrap();
    assert!(matches!(
        worker.append(0),
        Err(ExecutionError::Growth(GrowthStatus::Reserve(
            GrowthError::ByteBudget
        )))
    ));
    assert_eq!(worker.start().unwrap(), 7);
    assert_eq!(db.management().storage_info().unwrap().published, 0);
    let values = db.into_values().unwrap();
    assert_eq!(values.last, ID);
    assert!(values.entries().eq([]));
}

stm_module! {
    pub mod names {
        pub shared {
            tag: u32,
            #[growable]
            seen: Set<u32, 3>,
        }
        pub transaction register(id: SymbolId, n: u32) -> bool { seen.insert(n) }
    }
}

#[test]
fn no_pairs_use_wide_ss_stm_and_validate_the_symbol_table_before_growth() {
    let table = Symbols::new(["a"]).unwrap();
    let other = Symbols::new(["a"]).unwrap();
    let db: GroupedStm<names::Initial> =
        names::Stm::with_initial_grouped(names::Initial { tag: 8 }, &table).unwrap();
    for db in [
        db,
        names::builder()
            .version_groups()
            .build(names::Initial { tag: 8 }, &table)
            .unwrap(),
    ] {
        ordinary(&db);
        let mut worker = db.worker().unwrap();
        assert!(matches!(
            worker.register(other.id("a").unwrap(), 1),
            Err(ExecutionError::Transaction(Failure::Invalid))
        ));
        assert_eq!(db.management().storage_info().unwrap().published, 0);
        assert!(worker.register(table.id("a").unwrap(), 2).unwrap());
        let values = db.into_values().unwrap();
        assert_eq!(values.tag, 8);
        assert!(values.seen().eq([2]));
    }
}

#[cfg(feature = "delegation")]
mod delegation {
    use super::*;
    use effect_stm::{
        WaitPolicy,
        alloc::{GrowthPolicy, MANAGEMENT_READS, MANAGEMENT_WRITES, Manager},
        delegation::{AsyncGrowthStatus, AsyncRuntime, Runtime},
        spi::{WaitPort, WaitStorage, WaitStorageRef, WakerPort},
    };
    use std::{
        pin::pin,
        sync::Mutex,
        task::{Context, Poll, Waker},
    };

    const GROW: GrowthPolicy = GrowthPolicy {
        max_additions: 1,
        max_resubmissions: 1,
    };

    #[test]
    fn explicit_yield_hook_and_manager_resubmit_a_shortage_once() {
        let db = journal::Stm::new_grouped().unwrap();
        let runtime = Runtime::builder(&db)
            .yield_hook(std::thread::yield_now)
            .max_attempts(3)
            .instruction_budget(journal::append::K)
            .build()
            .unwrap();
        let mut worker = runtime.worker().unwrap();
        let mut manager = Manager::new(Policy::max_attempts(3).unwrap()).unwrap();
        let call = journal::append::bind(&db, ID).unwrap();
        let run = worker.run_with_growth(call, &mut manager, GROW).unwrap();
        assert!(matches!(run.status, GrowthStatus::Complete));
        assert_eq!((run.additions, run.resubmissions), (1, 1));
        assert_eq!(run.user.result, Ok(1));
        assert_eq!(worker.run(journal::take::bind(&db).unwrap()).unwrap(), ID);
    }

    #[derive(Default)]
    struct Port {
        storage: WaitStorage<1>,
        target: Mutex<Option<Waker>>,
    }

    impl WaitPort<1> for Port {
        fn storage(&self) -> WaitStorageRef<'_> {
            self.storage.as_ref()
        }
        fn register(&self, _: usize) {}
        fn unregister(&self, _: usize) {
            self.target.lock().unwrap().take();
        }
        fn wake(&self, _: usize) {
            let target = self.target.lock().unwrap().clone();
            if let Some(waker) = target {
                waker.wake()
            }
        }
    }

    impl WakerPort<1> for Port {
        fn register_waker(&self, _: usize, waker: &Waker) {
            *self.target.lock().unwrap() = Some(waker.clone());
        }
    }

    #[test]
    fn explicit_ports_keep_growth_separate_from_the_condition_limit() {
        let db = journal::Stm::new_grouped()
            .unwrap()
            .with_waiters(Port::default());
        let runtime = AsyncRuntime::builder(db)
            .reply_port(Port::default())
            .max_attempts(3)
            .max_delegates(1)
            .instruction_budget(journal::append::K)
            .build()
            .unwrap();
        {
            let mut worker = runtime.worker().unwrap();
            let mut manager = Manager::new(Policy::max_attempts(3).unwrap()).unwrap();
            let call = journal::append::bind(runtime.store(), ID).unwrap();
            let mut task = pin!(
                worker.run_with_growth_async::<_, Port, 1, MANAGEMENT_READS, MANAGEMENT_WRITES, _>(
                    call,
                    &mut manager,
                    GROW,
                    WaitPolicy::max_resubmissions(0),
                )
            );
            let mut cx = Context::from_waker(Waker::noop());
            assert!(task.as_mut().poll(&mut cx).is_pending());
            let Poll::Ready(Ok(run)) = task.as_mut().poll(&mut cx) else {
                panic!("expected one growth resubmission")
            };
            assert!(matches!(run.status, AsyncGrowthStatus::Complete));
            assert_eq!((run.additions, run.resubmissions), (1, 1));
            assert_eq!(run.user.stats.resubmissions, 0);
            assert_eq!(run.user.last.unwrap().0.result, Ok(1));
        }
        assert!(
            runtime
                .into_store()
                .into_values()
                .unwrap()
                .entries()
                .eq([ID])
        );
    }
}

#[cfg(feature = "std")]
mod waiting {
    use super::*;
    use effect_stm::{WaitError, dispatch::AsyncWaitStore};
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    #[test]
    fn changing_selection_preserves_budget_waiters_and_delegation() {
        let plain = journal::Stm::<effect_stm::__DefaultBackend>::hosted(Host);
        let runtime = journal::builder()
            .memory_budget(plain.initial_bytes().unwrap())
            .version_groups()
            .delegation(1)
            .waiters(1)
            .without_version_groups()
            .build()
            .unwrap();
        fn check(_: &impl AsyncStore<Backend = effect_stm::__DefaultBackend>) {}
        check(runtime.store());
        {
            let mut worker = runtime.worker().unwrap();
            assert_eq!(runtime.store().registry().port().capacity(), 1);
            assert!(matches!(
                worker.append(ID),
                Err(ExecutionError::Growth(GrowthStatus::Reserve(
                    GrowthError::ByteBudget
                )))
            ));
            assert_eq!(worker.wait().start().unwrap(), 0);
        }
        assert_eq!(runtime.into_store().into_values().unwrap().last, 0);
        let grouped_runtime = journal::builder()
            .without_version_groups()
            .waiters(1)
            .delegation(1)
            .version_groups()
            .build()
            .unwrap();
        grouped(grouped_runtime.store());
        assert_eq!(
            grouped_runtime.worker().unwrap().wait().append(ID).unwrap(),
            1
        );
    }

    #[test]
    fn cancelling_after_publication_and_during_a_wait_releases_the_worker() {
        let db = journal::builder()
            .version_groups()
            .waiters(1)
            .build()
            .unwrap();
        grouped(&db);
        assert_eq!(db.wait_buckets(), 0);
        let mut worker = db.worker().unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        {
            let mut task = pin!(worker.wait_async().append(1));
            assert!(task.as_mut().poll(&mut cx).is_pending());
            assert_eq!(db.management().storage_info().unwrap().published, 1);
        }
        {
            let mut task = pin!(worker.wait_async().take());
            assert!(task.as_mut().poll(&mut cx).is_pending());
            assert!(matches!(
                db.worker().unwrap().wait().take(),
                Err(ExecutionError::Wait(WaitError::WaiterFull))
            ));
        }
        assert!(db.registry().port().ticket(0).is_none());
        assert_eq!(worker.wait().append(ID).unwrap(), 1);
        assert_eq!(worker.wait().take().unwrap(), ID);
        assert!(db.into_values().unwrap().entries().eq([]));
    }

    #[test]
    fn delegated_growth_honors_the_budget_and_resubmits_only_the_original_input() {
        let builder = journal::Stm::<Grouped>::hosted(Host);
        let bytes = builder.initial_bytes().unwrap();
        let runtime = journal::builder()
            .memory_budget(bytes)
            .delegation(1)
            .version_groups()
            .build()
            .unwrap();
        grouped(runtime.store());
        {
            let mut worker = runtime.worker().unwrap();
            assert!(matches!(
                worker.append(ID),
                Err(ExecutionError::Growth(GrowthStatus::Reserve(
                    GrowthError::ByteBudget
                )))
            ));
            assert_eq!(worker.start().unwrap(), 0);
        }
        assert_eq!(runtime.into_store().into_values().unwrap().last, 0);

        let runtime = journal::builder()
            .version_groups()
            .delegation(1)
            .build()
            .unwrap();
        assert_eq!(runtime.worker().unwrap().append(ID).unwrap(), 1);
        assert!(
            runtime
                .into_store()
                .into_values()
                .unwrap()
                .entries()
                .eq([ID])
        );

        let runtime = journal::builder()
            .version_groups()
            .memory_budget(builder.maximum_bytes().unwrap())
            .waiters(1)
            .delegation(2)
            .with_initial(journal::Initial {
                open: false,
                ..Default::default()
            })
            .unwrap();
        grouped(runtime.store());
        {
            let mut worker = runtime.worker().unwrap();
            let mut peer = runtime.worker().unwrap();
            let mut cx = Context::from_waker(Waker::noop());
            let mut pending = pin!(worker.wait_async().append(ID));
            assert!(pending.as_mut().poll(&mut cx).is_pending());
            assert_eq!(
                runtime
                    .store()
                    .management()
                    .storage_info()
                    .unwrap()
                    .published,
                1
            );
            // The first poll published the segment. The next two polls
            // perform the failed check and recheck with a registration.
            assert!(pending.as_mut().poll(&mut cx).is_pending());
            assert!(pending.as_mut().poll(&mut cx).is_pending());
            assert!(runtime.store().registry().port().ticket(0).is_some());
            assert_eq!(peer.start().unwrap(), 0);
            assert!(matches!(pending.as_mut().poll(&mut cx), Poll::Ready(Ok(1))));
            assert_eq!(peer.wait().take().unwrap(), ID);
        }
        let values = runtime.into_store().into_values().unwrap();
        assert_eq!((values.count, values.last), (1, ID));
        assert!(values.entries().eq([]));
    }
}
