//! The async table must preserve both the binding and the retry dependency
//! after the issuer releases its borrow.
#![forbid(unsafe_code)]

use stm::{
    Error, Policy,
    dispatch::{AsyncCall, AsyncStore, AsyncWaitStore, Domain, GrowableError, SharedError},
    retry::Access,
    segmented::AsyncGrowthStore,
};
use stm_backends::SsStm;
use stm_host::{Host, HostWaitPort, Manager};

fn policy() -> Policy {
    Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

stm::stm_module! {
    pub mod explicit {
        pub transaction add(dst: Var<u32>, src: Array<2,u32>, index: u32) -> u32 {
            write(dst, read(dst) + read(src[index]));
            read(dst)
        }
        pub transaction wait(x: Var<u32>) -> u32 {
            check(read(x) > 0);
            read(x)
        }
    }
}

#[test]
fn owned_offsets_survive_moves_but_not_domain_replacement() {
    use explicit::*;
    let make =
        || Domain::new(Stm::<SsStm>::with_layout(Layout::fixed([10, 20, 30])).unwrap()).unwrap();
    let domain = make();
    let other = make();
    let db = domain.store();
    let mut cx = db.context();
    let call = || {
        add::bind(
            db,
            db.values().at(1).unwrap(),
            db.values().slice::<2>(1).unwrap(),
            1,
        )
        .unwrap()
    };
    assert_eq!(call().prepare(&other).err(), Some(Error::ForeignStore));
    let input = call().prepare(&domain).unwrap();
    assert_eq!(input.keys, [1, usize::MAX, usize::MAX]);
    let foreign = AsyncStore::request(&other, &mut cx, input.request, policy());
    assert_eq!(foreign.report.result.err(), Some(Error::ForeignStore));
    assert_eq!(
        (
            foreign.report.attempts,
            foreign.report.conflicts,
            foreign.retry
        ),
        (0, 0, None)
    );
    let moved = Box::new(domain);
    let fail = AsyncStore::request(
        &moved,
        &mut cx,
        input.request,
        policy().with_instruction_budget(add::K - 1),
    );
    assert_eq!(fail.report.result.err(), Some(Error::Budget));
    assert_eq!((fail.report.attempts, fail.retry), (1, None));
    let success = AsyncStore::request(&moved, &mut cx, input.request, policy());
    assert!(success.report.result.is_ok());
    let next = Domain::new(moved.into_store()).unwrap();
    let stale = AsyncStore::request(&next, &mut cx, input.request, policy());
    assert_eq!(stale.report.result.err(), Some(Error::ForeignStore));
    assert_eq!(stale.report.attempts, 0);
    assert_eq!(next.into_store().into_values(), [10, 50, 30]);
    assert_eq!(other.into_store().into_values(), [10, 20, 30]);
}

#[test]
fn only_a_waiting_store_carries_dependencies_and_honors_close() {
    use explicit::*;
    let db = Stm::<SsStm>::with_layout(Layout::fixed([0])).unwrap();
    let domain = Domain::new(db).unwrap();
    let db = domain.store();
    let mut cx = db.context();
    let packet = wait::bind(db, db.values().at(0).unwrap())
        .unwrap()
        .prepare(&domain)
        .unwrap()
        .request;
    let plain = AsyncStore::request(&domain, &mut cx, packet, policy());
    assert_eq!(plain.report.result.err(), Some(Error::WouldBlock));
    assert_eq!(plain.retry, None);

    let waiting = Domain::new(
        domain
            .into_store()
            .with_waiters::<1, _>(HostWaitPort::new()),
    )
    .unwrap();
    let db = waiting.store();
    let packet = wait::bind_wait(db, db.values().at(0).unwrap())
        .unwrap()
        .prepare(&waiting)
        .unwrap()
        .request;
    let live = AsyncStore::request(&waiting, &mut cx, packet, policy());
    assert_eq!(live.report.result.err(), Some(Error::WouldBlock));
    assert!(matches!(live.retry, Some(Access::Buckets(_))));
    db.close_waiters();
    let closed = AsyncStore::request(&waiting, &mut cx, packet, policy());
    assert_eq!(closed.report.result.err(), Some(Error::WouldBlock));
    assert_eq!((closed.report.attempts, closed.retry), (0, None));
}

#[tokio::test(flavor = "current_thread")]
async fn runtime_decodes_explicit_var_array_and_value_arguments() {
    use explicit::*;
    use stm::WaitPolicy;
    use stm_delegation::{AsyncRuntime, Role};

    let db = Stm::<SsStm>::with_layout(Layout::fixed([0, 11, 22]))
        .unwrap()
        .with_waiters::<1, _>(HostWaitPort::new());
    let rt = AsyncRuntime::builder(db).max_attempts(3).build().unwrap();
    let mut worker = rt.worker().unwrap();
    let db = rt.store();
    let call = |i| {
        add::bind_wait(
            db,
            db.values().at(0).unwrap(),
            db.values().slice::<2>(1).unwrap(),
            i,
        )
        .unwrap()
    };
    let (failed, role) = worker.run_report_async(call(2)).await.unwrap();
    assert_eq!(
        (failed.result, failed.attempts, role),
        (Err(Error::OutOfBounds), 1, Role::Solo)
    );
    let (success, _) = worker.run_report_async(call(1)).await.unwrap();
    assert_eq!(success.result, Ok(22));
    let waited = worker
        .run_async(call(0), WaitPolicy::max_resubmissions(0))
        .await
        .unwrap();
    assert_eq!(waited.error, None);
    assert_eq!(waited.last.unwrap().0.result, Ok(33));
    drop(worker);
    assert_eq!(rt.into_store().into_values(), [33, 11, 22]);
}

stm::stm_module! {
    pub mod shared {
        pub shared { left: u32 = 0, right: u32 = 0, target: u32 = 0 }
        pub transaction choose(n: u32) -> u32 {
            or_else({
                write(target, n);
                check(read(left) != 0);
                1
            }, {
                write(target, n + 1);
                check(read(right) != 0);
                2
            })
        }
    }
}

#[test]
fn both_branches_contribute_dependencies_and_discard_writes() {
    use shared::*;
    let make = || {
        Domain::new(
            Stm::<SsStm>::new()
                .unwrap()
                .with_waiters::<1, _>(HostWaitPort::new()),
        )
        .unwrap()
    };
    let domain = make();
    let db = domain.store();
    let other = make();
    let mut cx = db.context();
    let call = || choose::bind(db, 3).unwrap();
    assert_eq!(call().prepare(&other).err(), Some(Error::ForeignStore));
    let packet = call().prepare(&domain).unwrap().request;
    let foreign = AsyncStore::request(&other, &mut cx, packet, policy());
    assert_eq!(
        foreign.report.result.err(),
        Some(SharedError::Stm(Error::ForeignStore))
    );
    assert_eq!((foreign.report.attempts, foreign.retry), (0, None));
    let pending = AsyncStore::request(&domain, &mut cx, packet, policy());
    assert_eq!(
        pending.report.result.err(),
        Some(SharedError::Stm(Error::WouldBlock))
    );
    let Some(Access::Buckets(buckets)) = pending.retry else {
        panic!("missing dependency")
    };
    assert!(buckets.iter().eq([0, 1]));
    let handle = db.registry().register().unwrap();
    assert!(handle.is_armed().unwrap());
    db.wake_all();
    assert!(!handle.is_armed().unwrap());
    drop(handle);
    db.close_waiters();
    let closed = AsyncStore::request(&domain, &mut cx, packet, policy());
    assert_eq!((closed.report.attempts, closed.retry), (0, None));
    assert_eq!(domain.into_store().into_values().target, 0);
}

stm::stm_module! {
    pub mod growable {
        pub shared {
            count: u32 = 0,
            #[growable] items: List<u32, 65>,
        }
        pub transaction offer(value: u32) -> u32 {
            write(count, read(count) + 1);
            items.push_back(value);
            read(count)
        }
    }
}

#[test]
fn shortage_is_distinct_from_retry_and_replay_uses_the_new_table() {
    use growable::*;
    let builder = Stm::<SsStm>::hosted(Host);
    let bytes = builder.maximum_bytes().unwrap();
    let domain = Domain::new(builder.budget(bytes).new().unwrap()).unwrap();
    let db = domain.store();
    let mut cx = db.context();
    let packet = offer::bind(db, 42)
        .unwrap()
        .prepare(&domain)
        .unwrap()
        .request;
    let failed = AsyncStore::request(&domain, &mut cx, packet, policy());
    let Err(GrowableError::PoolExhausted(shortage)) = failed.report.result else {
        panic!("missing verified shortage")
    };
    assert_eq!(failed.retry, None);
    let mut manager = Manager::<SsStm>::new(policy()).unwrap();
    assert!(matches!(
        db.grow_once(shortage, &mut manager, true).result,
        Ok(true)
    ));
    let replay = AsyncStore::request(&domain, &mut cx, packet, policy());
    assert!(replay.report.result.is_ok());
    let image = domain.into_store().into_values().unwrap();
    assert_eq!(image.count, 1);
    assert!(image.items().eq([42]));
}
