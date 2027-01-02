//! Indexed calls retain logical coordinates across worker and dispatcher retries.
#![forbid(unsafe_code)]
#![cfg(feature = "ss-stm")]

use effect_stm::prelude::*;

stm_module! {
    pub mod ring {
        pub shared { items: Deque<[u64; 2], 2> }
        pub transaction size() -> u32 { items.len() }
        pub transaction prepend(value: u64) -> u32 {
            items.push_front([value; 2]);
            items.len()
        }
        pub transaction exchange(i: u32, j: u32, value: u64) -> u64 {
            let previous = read(items[i][j]);
            write(items[i][j], value);
            previous
        }
    }
}

#[test]
fn fixed_worker_reuses_its_context_after_bounds_and_budget_failures() {
    let db = ring::new().unwrap();
    let mut worker = db.worker();
    let bounds = Err(Failure::Stm(Fault::OutOfBounds));
    assert_eq!(worker.exchange(0, 0, 1), bounds);
    assert_eq!(worker.prepend(11), Ok(1));
    assert_eq!(worker.prepend(22), Ok(2));
    assert_eq!(worker.exchange(0, 2, 1), bounds);
    let budget = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(ring::exchange::K - 1);
    let mut limited = db.worker_with(budget);
    assert_eq!(limited.exchange(1, 1, 33), Err(Failure::Stm(Fault::Budget)));
    assert_eq!(limited.size(), Ok(2));
    assert_eq!(worker.exchange(1, 1, u64::MAX), Ok(11));
    assert!(db.into_values().items().eq([[22, 22], [11, u64::MAX]]));
}

#[cfg(feature = "alloc")]
stm_module! {
    pub mod blocks {
        pub struct Entry { state: u32, peer: u64 }
        pub shared { #[growable] items: Deque<[Entry; 3], 24> }
        pub transaction append(state: u32) -> u32 {
            items.push_back([Entry { state: state, peer: 0u64 }; 3]);
            items.len()
        }
        pub transaction prepend(state: u32) -> u32 {
            items.push_front([Entry { state: state, peer: 0u64 }; 3]);
            items.len()
        }
        pub transaction update(i: u32, j: u32, peer: u64) -> Entry {
            write(items[i][j].peer, peer);
            read(items[i][j])
        }
        pub transaction replace_when(i: u32, j: u32, expected: u64, peer: u64) -> Entry {
            let previous = read(items[i][j].peer);
            write(items[i][j].peer, peer);
            check(previous == expected);
            read(items[i][j])
        }
    }
}

#[cfg(feature = "alloc")]
#[test]
fn growable_workers_keep_adjacent_values_intact_across_block_boundaries() {
    use blocks::Entry;
    use effect_stm::client::ExecutionError;
    macro_rules! exercise {
        ($db:expr) => {{
            let db = $db.unwrap();
            let mut worker = db.worker().unwrap();
            assert!(matches!(
                worker.update(0, 0, 1),
                Err(ExecutionError::Transaction(Failure::Stm(
                    Fault::OutOfBounds
                )))
            ));
            assert_eq!(db.management().storage_info().unwrap().published, 0);
            let mut expected = Vec::new();
            for state in 1..=9 {
                assert_eq!(worker.append(state).unwrap(), state);
                expected.push([Entry { state, peer: 0 }; 3]);
            }
            for (i, j, peer) in [(7, 2, u64::MAX), (8, 0, 1 << 48), (7, 1, 42)] {
                let entry = &mut expected[i as usize][j as usize];
                entry.peer = peer;
                assert_eq!(worker.update(i, j, peer).unwrap(), *entry);
            }
            assert!(db.into_values().unwrap().items().eq(expected));
        }};
    }
    exercise!(blocks::new_ungrouped());
    #[cfg(feature = "version-groups")]
    {
        use effect_stm::spi::VersionGroups;
        // Each peer shares its two words independently of the state and its neighbors.
        assert_eq!(
            &blocks::__VersionGroups::NODE_HEADS[5..=10],
            &[5, 6, 6, 8, 9, 9]
        );
        exercise!(blocks::Stm::new_grouped());
    }
}

#[cfg(feature = "std")]
#[test]
fn delegated_wait_rechecks_the_shifted_index_and_discards_speculative_writes() {
    use blocks::Entry;
    use effect_stm::{Error, client::ExecutionError, dispatch::SharedError};
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };
    macro_rules! exercise {
        ($builder:expr) => {{
            let rt = $builder.delegation(2).waiters(1).build().unwrap();
            {
                let mut reader = rt.worker().unwrap();
                let mut writer = rt.worker().unwrap();
                assert!(matches!(
                    reader.update(0, 0, 1),
                    Err(ExecutionError::Dispatched(SharedError::Stm(
                        Error::OutOfBounds
                    )))
                ));
                assert_eq!(rt.store().management().storage_info().unwrap().published, 0);
                assert_eq!(writer.append(11).unwrap(), 1);
                let mut cx = Context::from_waker(Waker::noop());
                let mut task = pin!(reader.wait_async().replace_when(0, 2, 7, u64::MAX));
                assert!(task.as_mut().poll(&mut cx).is_pending());
                assert_eq!(writer.prepend(22).unwrap(), 2);
                assert!(task.as_mut().poll(&mut cx).is_pending());
                assert_eq!(
                    writer.update(0, 2, 7).unwrap(),
                    Entry { state: 22, peer: 7 }
                );
                assert!(matches!(
                    task.as_mut().poll(&mut cx),
                    Poll::Ready(Ok(Entry {
                        state: 22,
                        peer: u64::MAX
                    }))
                ));
            }
            let mut front = [Entry { state: 22, peer: 0 }; 3];
            front[2].peer = u64::MAX;
            let old = [Entry { state: 11, peer: 0 }; 3];
            assert!(
                rt.into_store()
                    .into_values()
                    .unwrap()
                    .items()
                    .eq([front, old])
            );
        }};
    }
    exercise!(blocks::builder().without_version_groups());
    #[cfg(feature = "version-groups")]
    exercise!(blocks::builder().version_groups());
}

#[cfg(all(feature = "std", feature = "global"))]
#[path = "../../../verification/async_delegation/script.rs"]
mod script;

#[cfg(all(feature = "std", feature = "global"))]
#[test]
fn delegated_member_exchanges_the_new_front_after_the_leader_prepends() {
    use effect_stm::delegation::{AsyncRuntime, Role};
    use script::{LIMIT, OPEN, RELEASE, Script};
    use std::{
        pin::pin,
        sync::atomic::Ordering::SeqCst,
        task::{Context, Poll, Waker},
        thread,
        time::Instant,
    };
    fn ready<T>(future: impl Future<Output = T>) -> T {
        let Poll::Ready(value) = pin!(future).poll(&mut Context::from_waker(Waker::noop())) else {
            panic!("unexpected suspension outside the handoff")
        };
        value
    }
    let rt =
        AsyncRuntime::builder(ring::Stm::<Script<effect_stm::__DefaultBackend>>::new().unwrap())
            .max_attempts(8)
            .max_delegates(2)
            .build()
            .unwrap();
    // The script injects eight exhausted requests per worker and pauses
    // the first retry of request 33 until the other participant submits its call.
    let prime = || {
        let mut worker = rt.worker().unwrap();
        for _ in 0..31 {
            let call = ring::size::bind(rt.store()).unwrap();
            let _ = ready(worker.run_report_async(call)).unwrap();
        }
        worker
    };
    thread::scope(|scope| {
        let mut member = prime();
        let seed = ring::prepend::bind(rt.store(), 11).unwrap();
        assert_eq!(
            ready(member.run_report_async(seed)).unwrap().0.result,
            Ok(1)
        );
        assert!(member.delegation_enabled());
        let leader = scope.spawn(|| {
            let mut worker = prime();
            let call = ring::size::bind(rt.store()).unwrap();
            assert_eq!(
                ready(worker.run_report_async(call)).unwrap().0.result,
                Ok(1)
            );
            assert!(worker.delegation_enabled());
            let call = ring::prepend::bind(rt.store(), 22).unwrap();
            ready(worker.run_report_async(call)).unwrap()
        });
        let start = Instant::now();
        while !OPEN.load(SeqCst) {
            assert!(start.elapsed() < LIMIT);
            thread::yield_now();
        }
        let call = ring::exchange::bind(rt.store(), 0, 1, u64::MAX).unwrap();
        let mut reply = pin!(member.run_report_async(call));
        let pending = reply.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        RELEASE.store(true, SeqCst);
        assert!(pending.is_pending());
        let (first, role) = leader.join().unwrap();
        assert!(matches!(role, Role::Leader(_)));
        assert_eq!(first.result, Ok(2));
        let (second, role) = ready(reply).unwrap();
        assert!(matches!(role, Role::Member(_)));
        assert_eq!(
            (second.result, second.attempts, second.conflicts),
            (Ok(22), 2, 1)
        );
    });
    assert!(
        rt.into_store()
            .into_values()
            .items()
            .eq([[22, u64::MAX], [11, 11]])
    );
}
