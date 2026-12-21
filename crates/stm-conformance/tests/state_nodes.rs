//! Reuse one context after every failure on each real store.
#![forbid(unsafe_code)]
// Private copies for physical-image and fault-injection checks.
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/states.rs");
}

#[path = "support/backends.rs"]
mod backends;
#[path = "support/state_values.rs"]
mod vectors;

use crate::images::states::{self, Context, Image, State, State::Idle};
use stm::{Backend, Error, Policy, SegmentedError};
use stm_host::spi::PoolStore;
use vectors::{VALUES, WIDE};

#[derive(Clone, Copy)]
enum Request {
    Start,
    Publish(Option<State>, bool),
    Renew(bool),
}
use Request::*;

fn sequence(mut call: impl FnMut(Request, Policy) -> Result<State, Error>) {
    let policy = Policy::max_attempts(2).unwrap();
    let inspect = Publish(None, false);
    assert_eq!(call(Start, policy), Ok(Idle));
    assert_eq!(call(inspect, policy), Ok(WIDE));
    assert_eq!(call(Renew(true), policy), Err(Error::InvalidRef));
    assert_eq!(call(inspect, policy), Ok(WIDE));
    assert_eq!(call(Renew(false), policy), Ok(Idle));
    let mut old = Idle;
    for (value, _) in VALUES {
        let update = Publish(Some(value), false);
        assert_eq!(
            call(update, policy.with_instruction_budget(0)),
            Err(Error::Budget)
        );
        assert_eq!(
            call(Publish(Some(value), true), policy),
            Err(Error::Aborted(7))
        );
        assert_eq!(call(inspect, policy), Ok(old));
        assert_eq!(call(update, policy), Ok(value));
        assert_eq!(call(inspect, policy), Ok(value));
        old = value;
    }
}

fn fixed<B: Backend>() {
    macro_rules! check {
        ($m:ty) => {{
            let db = Image::<B, 9>::pool::<1, State, $m>(0).unwrap();
            let mut cx = Context::<B, 12, 12>::new();
            sequence(|op, policy| {
                let p = db.pool_for_worker(0);
                let r = match op {
                    Start => states::start::bind(&db, p, WIDE)
                        .unwrap()
                        .run(&mut cx, policy),
                    Renew(stale) => states::renew::bind(&db, p, stale)
                        .unwrap()
                        .run(&mut cx, policy),
                    Publish(value, stop) => {
                        states::publish::bind(&db, p, value.unwrap_or(Idle), value.is_some(), stop)
                            .unwrap()
                            .run(&mut cx, policy)
                    }
                };
                assert_eq!((r.attempts, r.conflicts), (1, 0));
                r.result
            });
            assert_eq!(db.image(), [5, 0, 5, 0, 0, 0, 0, 0, 0]);
        }};
    }
    check!(stm::FreeList);
    check!(stm::Bitmap);
    check!(stm::HierarchicalBitmap);
    check!(stm::WorkerFreeList<1>);
}

fn segmented<B: stm_spi::SegmentedBackend>() {
    macro_rules! check {
        ($m:ty) => {{
            let db = PoolStore::<B, 14, 1, 1, State, $m>::try_new([0; 14], 1, u64::MAX).unwrap();
            let mut cx = Context::<B, 12, 12>::new();
            sequence(|op, policy| {
                let p = states::fixture::pool(&db);
                let r = match op {
                    Start => states::fixture::start_segment(&db, p, WIDE)
                        .unwrap()
                        .run(&mut cx, policy),
                    Renew(stale) => states::fixture::renew_segment(&db, p, stale)
                        .unwrap()
                        .run(&mut cx, policy),
                    Publish(value, stop) => states::fixture::publish_segment(
                        &db,
                        p,
                        value.unwrap_or(Idle),
                        value.is_some(),
                        stop,
                    )
                    .unwrap()
                    .run(&mut cx, policy),
                };
                assert_eq!((r.attempts, r.conflicts), (1, 0));
                r.result.map_err(|e| match e {
                    SegmentedError::Stm(e) => e,
                    other => panic!("unexpected segment failure {other:?}"),
                })
            });
            let (header, segment) = db.into_values().unwrap();
            assert_eq!(header[..5], [5, 0, 0, 0, 1]);
            assert_eq!(segment.take(6).collect::<Vec<_>>(), [5, 0, 0, 0, 0, 0]);
        }};
    }
    check!(stm::FreeList);
    check!(stm::Bitmap);
    check!(stm::HierarchicalBitmap);
    check!(stm::WorkerFreeList<1>);
    check!(stm::Indexed);
}

#[test]
fn enum_nodes_on_every_backend_and_pool_policy() {
    backends::for_backends!(B => {
        fixed::<B>();
        segmented::<B>();
    });
}

#[test]
fn arena_reuses_context_after_budget_and_capacity_failures() {
    fn check<B: Backend>() {
        let db = Image::<B, 11>::blank::<2, State>(0).unwrap();
        let mut cx = Context::<B, 5, 5>::new();
        let mut short_writes = Context::<B, 5, 4>::new();
        let mut short_reads = Context::<B, 4, 5>::new();
        let policy = Policy::max_attempts(2).unwrap();
        let call = |x, change| states::arena::bind(&db, db.nodes(), x, change, false).unwrap();
        let mut old = Idle;
        for (x, _) in VALUES {
            let set = || call(x, true);
            let get = || call(Idle, false);
            assert_eq!(
                set().run(&mut short_writes, policy).result,
                Err(Error::WriteFull)
            );
            assert_eq!(get().run(&mut short_writes, policy).result, Ok(old));
            assert_eq!(
                get().run(&mut short_reads, policy).result,
                Err(Error::ReadFull)
            );
            assert_eq!(
                set()
                    .run(
                        &mut cx,
                        policy.with_instruction_budget(states::arena::K - 1)
                    )
                    .result,
                Err(Error::Budget)
            );
            assert_eq!(get().run(&mut cx, policy).result, Ok(old));
            assert_eq!(set().run(&mut short_reads, policy).result, Ok(x));
            assert_eq!(get().run(&mut cx, policy).result, Ok(x));
            old = x;
        }
    }
    backends::for_backends!(B => check::<B>());
}

stm_fixtures::stm_module! {
    pub mod linked {
        pub enum Payload { Wide { count: u64 }, Empty }
        pub struct Node { value: Payload, next: Ref<Node> }
        pub transaction setup(p: Pool<2, Node>) -> Payload {
            let r = alloc(p);
            let second = alloc(p);
            let initial = read(p[r].value);
            write(p[r], Node { value: Payload::Wide { count: 8589934595u64 }, next: second });
            write(p.root, r);
            initial
        }
        pub transaction inspect(p: Pool<2, Node>, revoke: bool) -> Payload {
            let r = read(p.root);
            if revoke {
                let second = read(p[r].next);
                free(p, second);
                let fresh = alloc(p);
                write(p[fresh].value, Payload::Empty);
            }
            let item = read(p[r]);
            item.value
        }
    }
}

#[test]
fn whole_read_checks_the_generation_after_the_wide_payload() {
    fn check<B: Backend>() {
        use linked::{Node, Payload::Wide};
        let db = linked::Image::<B, 13>::pool::<2, Node, stm::FreeList>(0).unwrap();
        let pool = || db.pool_for_worker(0);
        let mut cx = linked::Context::<B, 13, 13>::new();
        let policy = Policy::max_attempts(2).unwrap();
        assert_eq!(
            linked::setup::bind(&db, pool())
                .unwrap()
                .run(&mut cx, policy)
                .result,
            Ok(Wide { count: 0 })
        );
        for revoke in [true, false] {
            let report = linked::inspect::bind(&db, pool(), revoke)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(
                report.result,
                if revoke {
                    Err(Error::InvalidRef)
                } else {
                    Ok(Wide { count: 8589934595 })
                }
            );
        }
        assert_eq!(db.image(), [5, 0, 3, 0, 3, 2, 6, 3, 0, 0, 0, 0, 0]);
    }
    backends::for_backends!(B => check::<B>());
}
