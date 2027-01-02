//! Shared node references stay internal to generated workers and requests.
#![forbid(unsafe_code)]
#![cfg(feature = "ss-stm")]

use effect_stm::prelude::*;

stm_module! {
    pub mod chains {
        pub struct Link { amount: u64, next: Ref<Link> }
        pub shared {
            head: Ref<links>,
            links: Pool<Link, 2>,
            other: Pool<Link, 1>,
            spare: Ref<other>,
            total: u64 = 0u64,
        }
        fn seek(start: Ref<links>, depth: u32) -> Ref<links> {
            local { cursor: Ref<links> = start }
            for i in 0..bounded(depth, 2) {
                cursor = read(links[cursor].next);
            }
            cursor
        }
        fn remove() -> u64 {
            let r = read(head);
            if is_null(r) { retry(); }
            let item = read(links[r]);
            write(head, item.next);
            free(links, r);
            write(total, read(total) - item.amount);
            item.amount
        }
        pub transaction push(amount: u64) -> u64 {
            let r = alloc(links);
            write(links[r], Link { amount, next: read(head) });
            write(head, r);
            write(total, read(total) + amount);
            read(total)
        }
        pub transaction peek(depth: u32) -> u64 {
            read(links[seek(read(head),depth)].amount)
        }
        pub transaction pop_when(amount: u64) -> u64 {
            let previous = remove();
            check(previous == amount);
            previous
        }
        pub transaction reject_free() -> bool {
            let r = read(head);
            write(links[r].amount, 0u64);
            free(links, r);
            true
        }
        pub transaction save() -> u64 {
            let r = alloc(other);
            write(other[r], Link { amount: read(total), next: null(other) });
            write(spare, r);
            read(other[read(spare)].amount)
        }
    }
}

#[test]
fn fixed_workers_keep_regions_separate_and_recover_after_terminal_failures() {
    // Only the ordinary value participates in initialization and recovery.
    let db = chains::with_initial(chains::Initial { total: 5 }).unwrap();
    let mut w = db.worker();
    assert_eq!(chains::CELLS, 21);
    assert_eq!(w.peek(0), Err(Failure::Stm(Fault::InvalidRef)));
    assert_eq!(w.push(7), Ok(12));
    assert_eq!(w.push(1 << 40), Ok((1 << 40) + 12));
    assert_eq!(w.push(11), Err(Failure::Full));
    assert_eq!(w.save(), Ok((1 << 40) + 12));
    assert_eq!(w.reject_free(), Err(Failure::StillReferenced));
    assert_eq!(w.peek(0), Ok(1 << 40));
    assert_eq!(w.peek(1), Ok(7));
    assert_eq!(w.pop_when(7), Err(Failure::Stm(Fault::WouldBlock)));
    assert_eq!(w.pop_when(1 << 40), Ok(1 << 40));
    assert_eq!(w.push(13), Ok(25));
    assert_eq!(w.pop_when(13), Ok(13));
    assert_eq!(w.pop_when(7), Ok(7));
    let chains::Values { total } = db.into_values();
    assert_eq!(total, 5);
}

#[cfg(feature = "version-groups")]
#[test]
fn grouping_keeps_each_root_and_node_word_independent() {
    use effect_stm::spi::VersionGroups;
    assert_eq!(chains::__VersionGroups::FIXED, &[(19, 19), (20, 19)]);
    assert!(chains::__VersionGroups::FAMILIES.is_empty());
}

#[cfg(feature = "alloc")]
stm_module! {
    pub mod journal {
        pub struct Record { value: u64 }
        pub shared {
            current: Ref<records>,
            records: Pool<Record, 1>,
            pending: List<u64, 1>,
            #[growable] history: Deque<u64, 4>,
        }
        pub transaction begin(item: Record) -> u64 {
            let r = alloc(records);
            write(records[r], item);
            write(current, r);
            pending.push_back(item.value);
            read(records[r].value)
        }
        pub transaction finish(detach: bool) -> Record {
            let r = read(current);
            let item = read(records[r]);
            check(pending.pop_front() == item.value);
            if detach { write(current, null(records)); }
            free(records, r);
            history.push_back(item.value);
            item
        }
        pub transaction previous(i: u32) -> u64 { read(history[i]) }
    }
}

#[cfg(feature = "alloc")]
#[test]
fn fixed_pool_exhaustion_never_requests_growth_and_real_growth_replays_the_release() {
    use effect_stm::client::ExecutionError;
    use journal::Record;
    macro_rules! exercise {
        ($db:expr) => {{
            let db = $db.unwrap();
            let mut w = db.worker().unwrap();
            let item = Record { value: u64::MAX };
            assert_eq!(w.begin(item).unwrap(), item.value);
            assert!(matches!(
                w.begin(item),
                Err(ExecutionError::Transaction(Failure::Full))
            ));
            assert!(matches!(
                w.finish(false),
                Err(ExecutionError::Transaction(Failure::StillReferenced))
            ));
            assert_eq!(db.management().storage_info().unwrap().published, 0);
            assert_eq!(w.finish(true).unwrap(), item);
            assert_eq!(db.management().storage_info().unwrap().published, 1);
            assert_eq!(w.begin(Record { value: 42 }).unwrap(), 42);
            assert_eq!(w.finish(true).unwrap().value, 42);
            assert_eq!(w.previous(0).unwrap(), u64::MAX);
            let values = db.into_values().unwrap();
            assert!(values.history().eq([u64::MAX, 42]));
            assert_eq!(values.pending().len(), 0);
        }};
    }
    exercise!(journal::new_ungrouped());
    #[cfg(feature = "version-groups")]
    exercise!(journal::Stm::new_grouped());
}

#[cfg(feature = "std")]
#[test]
fn delegated_wait_rechecks_the_root_after_slot_reuse_and_never_waits_on_a_failed_free() {
    use effect_stm::{Error, client::ExecutionError, dispatch::SharedError};
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    let rt = chains::builder().waiters(1).delegation(2).build().unwrap();
    {
        let mut reader = rt.worker().unwrap();
        let mut writer = rt.worker().unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(
            reader.peek(0),
            Err(ExecutionError::Dispatched(SharedError::Stm(
                Error::InvalidRef
            )))
        );
        assert_eq!(writer.push(7), Ok(7));
        assert_eq!(
            pin!(reader.wait_async().reject_free())
                .as_mut()
                .poll(&mut cx),
            Poll::Ready(Err(ExecutionError::Dispatched(SharedError::Container(
                Failure::StillReferenced
            ))))
        );
        let mut take = pin!(reader.wait_async().pop_when(42));
        assert!(take.as_mut().poll(&mut cx).is_pending());
        assert_eq!(writer.peek(0), Ok(7));
        assert_eq!(writer.pop_when(7), Ok(7));
        assert!(take.as_mut().poll(&mut cx).is_pending());
        assert_eq!(writer.push(42), Ok(42));
        assert_eq!(take.as_mut().poll(&mut cx), Poll::Ready(Ok(42)));
    }
    assert_eq!(rt.into_store().into_values().total, 0);
}

#[cfg(all(feature = "std", feature = "global"))]
#[path = "../../../verification/async_delegation/script.rs"]
mod script;

#[cfg(all(feature = "std", feature = "global"))]
#[test]
fn delegated_member_follows_the_head_published_by_the_leader() {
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

    let db = chains::Stm::<Script<effect_stm::__DefaultBackend>>::new().unwrap();
    let rt = AsyncRuntime::builder(db)
        .max_attempts(8)
        .max_delegates(2)
        .build()
        .unwrap();
    // The script pauses the first retry of request 33 before taking a lock.
    let prime = || {
        let mut worker = rt.worker().unwrap();
        for _ in 0..31 {
            let call = chains::peek::bind(rt.store(), 0).unwrap();
            let _ = ready(worker.run_report_async(call)).unwrap();
        }
        worker
    };
    thread::scope(|scope| {
        let mut member = prime();
        let seed = chains::push::bind(rt.store(), 7).unwrap();
        assert_eq!(
            ready(member.run_report_async(seed)).unwrap().0.result,
            Ok(7)
        );
        assert!(member.delegation_enabled());
        let leader = scope.spawn(|| {
            let mut worker = prime();
            let call = chains::peek::bind(rt.store(), 0).unwrap();
            assert_eq!(
                ready(worker.run_report_async(call)).unwrap().0.result,
                Ok(7)
            );
            assert!(worker.delegation_enabled());
            let call = chains::push::bind(rt.store(), 42).unwrap();
            ready(worker.run_report_async(call)).unwrap()
        });
        let start = Instant::now();
        while !OPEN.load(SeqCst) {
            assert!(start.elapsed() < LIMIT);
            thread::yield_now();
        }
        let call = chains::pop_when::bind(rt.store(), 42).unwrap();
        let mut reply = pin!(member.run_report_async(call));
        let pending = reply.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        RELEASE.store(true, SeqCst);
        assert!(pending.is_pending());
        let (first, role) = leader.join().unwrap();
        assert!(matches!(role, Role::Leader(_)));
        assert_eq!(first.result, Ok(49));
        let (second, role) = ready(reply).unwrap();
        assert!(matches!(role, Role::Member(_)));
        assert_eq!(
            (second.result, second.attempts, second.conflicts),
            (Ok(42), 2, 1)
        );
    });
    assert_eq!(rt.into_store().into_values().total, 7);
}
