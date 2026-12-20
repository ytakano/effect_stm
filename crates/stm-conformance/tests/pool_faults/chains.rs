//! Typed pool failures on each real backend and free-space policy.
use super::*;
use crate::pool_oracle::{Allocator, Scheme};
use stm_workloads::chains::{Context, Reading, Stm, cycle, exchange, install, peek, pop, prepend};

const OLD: Reading = Reading { id: 1, value: 10 };
const NEW: Reading = Reading { id: 2, value: 20 };
const ZERO: Reading = Reading { id: 0, value: 0 };
const LIVE: [u32; 8] = [3, 0, 3, 1, 10, 0, 0, 0];
const FREE: [u32; 8] = [0, 0, 2, 1, 10, 0, 0, 1];

type Observed<B> = Fixture<AfterWrite<Inspect<B>>>;

pub(super) fn store<B: Backend, M: stm::PoolPolicy, const L: u32, const D: u32, const N: usize>(
    cells: [u32; N],
) -> Stm<Observed<B>, N, stm::TypedPool<L, D, Reading, M>> {
    from_snapshot(cells, || {
        Stm::<Observed<B>, N>::with_typed_pool::<L, D, Reading, M>(0).unwrap()
    })
}

// A failing DSL path is recovered with a read of the original record.
// Otherwise rerun the exact same transaction after each interruption.
macro_rules! cut {
    ($b:ty, $m:ty, $l:literal, $d:literal, $tx:ident($($arg:expr),*), $before:expr,
     $after:expr, $value:expr) => {
        cut!(@run $b, $m, $l, $d, $tx($($arg),*), $before, $after,
            Ok($value), $tx($($arg),*), $value)
    };
    ($b:ty, $m:ty, $tx:ident($($arg:expr),*), $err:expr) => {
        cut!(@run $b, $m, 1, 2, $tx($($arg),*), LIVE, LIVE, Err($err), peek(false), OLD)
    };
    (@run $b:ty, $m:ty, $l:literal, $d:literal, $tx:ident($($arg:expr),*), $before:expr,
     $after:expr, $result:expr, $recover:ident($($input:expr),*), $value:expr) => {{
        interrupt($before, $after, $result, $tx::Bounds::<$m>::K, &|policy| {
            let db = store::<$b, $m, $l, $d, _>($before);
            let pool = || db.pool_for_worker(0).unwrap();
            let mut cx = Context::<_, 16, 8>::new();
            assert_eq!(Inspect::<$b>::snapshot(), $before);
            let report = $tx::bind(&db, pool(), $($arg),*).unwrap().run(&mut cx, policy);
            let writes = after_write::observed();
            let cells = Inspect::<$b>::snapshot();
            if report.result.is_err() {
                let call = $recover::bind(&db, pool(), $($input),*).unwrap();
                assert_eq!(call.run(&mut cx, Policy::max_attempts(1).unwrap()), once(Ok($value)));
            }
            Trial { report, writes, cells, recovered: db.into_values() }
        })
    }};
}

fn dirty(scheme: Scheme) -> [u32; 8] {
    let mut free = FREE;
    free[6] = u32::MAX;
    // Lists borrow link zero for the next free number.
    if matches!(scheme, Scheme::Bitmap | Scheme::Hierarchy) {
        free[5] = 3;
    }
    free
}

fn writes<B: Backend>() {
    for_managers!(1, |M| {
        let free = dirty(M::SCHEME);
        let next = [5, 0, 5, 2, 20, 0, 0, 0];
        cut!(B, M, 1, 2, install(NEW), free, next, ZERO);
        let replaced = [3, 0, 3, 2, 20, 0, 0, 0];
        cut!(B, M, 1, 2, exchange(NEW, 0), LIVE, replaced, NEW);
        let partial = [3, 0, 3, 1, 20, 0, 0, 0];
        let mixed = Reading { id: 1, value: 20 };
        cut!(B, M, 1, 2, exchange(NEW, 1), LIVE, partial, mixed);
        let renewed = [5, 0, 5, 0, 0, 0, 0, 0];
        cut!(B, M, 1, 2, cycle(0), LIVE, renewed, ZERO);
        cut!(B, M, 1, 2, cycle(7), LIVE, FREE, OLD);

        // The RHS can release or even reallocate the resolved destination.
        for mode in [2, 3, 4] {
            let err = if mode == 4 {
                Error::Aborted(7)
            } else {
                Error::InvalidRef
            };
            cut!(B, M, exchange(NEW, mode), err);
        }
        for mode in 1..=6 {
            let err = match mode {
                5 => Error::WouldBlock,
                6 => Error::Aborted(7),
                _ => Error::InvalidRef, // double free, stale read or link
            };
            cut!(B, M, cycle(mode), err);
        }
    });

    for_managers!(4, |M| {
        let mut model = Allocator::<4, 1>::new(M::SCHEME);
        let mut values = [[0; 2]; 4];
        let mut head = 0;
        for x in [OLD, NEW] {
            let before = model.payload_cells::<22, 2>(0, head, 0, &values);
            let i = model.allocate(0).unwrap();
            model.links[i][0] = head;
            values[i] = [x.id, x.value];
            head = model.code(i);
            let after = model.payload_cells(0, head, 0, &values);
            cut!(B, M, 4, 1, prepend(x), before, after, 1);
            let mut popped = model.clone();
            popped.release(i);
            let released = popped.payload_cells(0, model.links[i][0], 0, &values);
            cut!(B, M, 4, 1, pop(), after, released, x);
        }
    });
}

#[test]
fn rollback_and_retry_after_every_typed_pool_write() {
    writes::<GlobalLock>();
    writes::<Tl2>();
    writes::<Norec>();
}

fn capacity<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    for_managers!(1, |M| {
        let db = store::<B, M, 1, 2, _>(LIVE);
        let pool = || db.pool_for_worker(0).unwrap();
        let swap = |mode| exchange::bind(&db, pool(), NEW, mode).unwrap();
        let mut one = Context::<_, 4, 1>::new();
        after_write::arm(None);
        assert_eq!(swap(0).run(&mut one, policy), once(Err(Error::WriteFull)));
        assert_eq!(after_write::observed(), [3]);
        assert_eq!(Inspect::<B>::snapshot(), LIVE);
        let partial = Reading { id: 1, value: 20 };
        assert_eq!(swap(1).run(&mut one, policy), once(Ok(partial)));
        let mixed = [3, 0, 3, 1, 20, 0, 0, 0];
        assert_eq!(Inspect::<B>::snapshot(), mixed);

        // Reading id after a single-field write needs a third read slot.
        // Reading both buffered fields after replacement needs only two.
        let mut two = Context::<_, 2, 2>::new();
        after_write::arm(None);
        let edit = exchange::bind(&db, pool(), OLD, 1).unwrap();
        assert_eq!(edit.run(&mut two, policy), once(Err(Error::ReadFull)));
        assert_eq!(after_write::observed(), [4]);
        assert_eq!(Inspect::<B>::snapshot(), mixed);
        assert_eq!(swap(0).run(&mut two, policy), once(Ok(NEW)));
        let replaced = [3, 0, 3, 2, 20, 0, 0, 0];
        assert_eq!(Inspect::<B>::snapshot(), replaced);

        // Renewal needs seven distinct writes, even though release and
        // allocation share the status and management slots.
        let mut six = Context::<_, 8, 6>::new();
        let renew = |mode| cycle::bind(&db, pool(), mode).unwrap();
        assert_eq!(renew(0).run(&mut six, policy), once(Err(Error::WriteFull)));
        assert_eq!(Inspect::<B>::snapshot(), replaced);
        assert_eq!(renew(7).run(&mut six, policy), once(Ok(NEW)));
        assert_eq!(db.into_values(), [0, 0, 2, 2, 20, 0, 0, 1]);
    });

    for_managers!(4, |M| {
        let mut model = Allocator::<4, 1>::new(M::SCHEME);
        let values = [[1, 10], [2, 20], [0, 0], [0, 0]];
        model.allocate(0).unwrap();
        model.allocate(1).unwrap();
        model.links[1][0] = model.code(0);
        let two = model.payload_cells::<22, 2>(0, model.code(1), 0, &values);
        let db = store::<B, M, 4, 1, _>(two);
        let push = || prepend::bind(&db, db.pool_for_worker(2).unwrap(), OLD).unwrap();
        let take = || pop::bind(&db, db.pool_for_worker(0).unwrap()).unwrap();
        // Pop needs a seventh read to return the head to its manager.
        let mut short = Context::<_, 6, 8>::new();
        assert_eq!(take().run(&mut short, policy), once(Err(Error::ReadFull)));
        assert_eq!(Inspect::<B>::snapshot(), two);
        assert_eq!(push().run(&mut short, policy), once(Ok(1)));
        model.allocate(2).unwrap();
        model.links[2][0] = model.code(1);
        let mut values = values;
        values[2] = [OLD.id, OLD.value];
        let three = model.payload_cells::<22, 2>(0, model.code(2), 0, &values);
        assert_eq!(Inspect::<B>::snapshot(), three);
        let mut four = Context::<_, 16, 4>::new();
        assert_eq!(push().run(&mut four, policy), once(Err(Error::WriteFull)));
        assert_eq!(Inspect::<B>::snapshot(), three);
        assert_eq!(take().run(&mut four, policy), once(Ok(OLD)));
        model.release(2);
        assert_eq!(
            db.into_values(),
            model.payload_cells(0, model.code(1), 0, &values)
        );
    });
}

#[test]
fn typed_pool_log_limits_preserve_payload_and_manager() {
    capacity::<GlobalLock>();
    capacity::<Tl2>();
    capacity::<Norec>();
}

fn generations<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    for_managers!(1, |M| {
        let mut penultimate = dirty(M::SCHEME);
        penultimate[2] = u32::MAX - 3;
        let db = store::<B, M, 1, 2, _>(penultimate);
        let mut cx = Context::<_, 16, 8>::new();
        let pool = || db.pool_for_worker(0).unwrap();
        let put = || install::bind(&db, pool(), NEW).unwrap();
        let renew = |mode| cycle::bind(&db, pool(), mode).unwrap();

        assert_eq!(Inspect::<B>::snapshot(), penultimate);
        assert_eq!(put().run(&mut cx, policy), once(Ok(ZERO)));
        let last = [u32::MAX, 0, u32::MAX, 2, 20, 0, 0, 0];
        assert_eq!(Inspect::<B>::snapshot(), last);
        let exhausted = once(Err(Error::GenerationExhausted));
        assert_eq!(renew(0).run(&mut cx, policy), exhausted);
        assert_eq!(Inspect::<B>::snapshot(), last);
        assert_eq!(renew(7).run(&mut cx, policy), once(Ok(NEW)));
        let retired = [0, 0, u32::MAX - 1, 2, 20, 0, 0, 1];
        assert_eq!(Inspect::<B>::snapshot(), retired);
        after_write::arm(None);
        assert_eq!(put().run(&mut cx, policy), exhausted);
        assert_eq!(after_write::observed(), [7]);
        assert_eq!(Inspect::<B>::snapshot(), retired);
        // No successful request remains on this exhausted empty pool.
        let read = peek::bind(&db, pool(), false).unwrap();
        assert_eq!(read.run(&mut cx, policy), once(Err(Error::WouldBlock)));
        assert_eq!(db.into_values(), retired);
        let fresh = store::<B, M, 1, 2, _>(FREE);
        let put = install::bind(&fresh, fresh.pool_for_worker(0).unwrap(), NEW).unwrap();
        assert_eq!(put.run(&mut cx, policy), once(Ok(ZERO)));
        assert_eq!(fresh.into_values(), [5, 0, 5, 2, 20, 0, 0, 0]);
    });

    for_managers!(4, |M| {
        // Node one is live. Node two is the first candidate and has used
        // all 29 generation bits. Nodes three and four remain available.
        let mut model = Allocator::<4, 1>::new(M::SCHEME);
        model.allocate(0).unwrap();
        let values = [[1, 10], [2, 20], [0, 0], [0, 0]];
        let mut before = model.payload_cells::<22, 2>(0, model.code(0), 0, &values);
        before[6] = 2 * (u32::MAX >> 3);
        model.audit_payload::<2>(&before, 0);
        let db = store::<B, M, 4, 1, _>(before);
        let mut cx = Context::<_, 16, 8>::new();
        let put = prepend::bind(&db, db.pool_for_worker(0).unwrap(), NEW).unwrap();
        assert_eq!(Inspect::<B>::snapshot(), before);
        after_write::arm(None);
        assert_eq!(
            put.run(&mut cx, policy),
            once(Err(Error::GenerationExhausted))
        );
        let head = if matches!(M::SCHEME, Scheme::Workers(_)) {
            19
        } else {
            18
        };
        assert_eq!(after_write::observed(), [head]);
        assert_eq!(Inspect::<B>::snapshot(), before);
        let take = pop::bind(&db, db.pool_for_worker(1).unwrap()).unwrap();
        assert_eq!(take.run(&mut cx, policy), once(Ok(OLD)));
        model.release(0);
        let mut after = model.payload_cells(0, 0, 0, &values);
        after[6] = before[6];
        let actual = db.into_values();
        assert_eq!(actual, after);
        model.audit_payload::<2>(&actual, 0);
    });
}

#[test]
fn last_generation_and_exhaustion_do_not_wrap_or_skip_a_candidate() {
    generations::<GlobalLock>();
    generations::<Tl2>();
    generations::<Norec>();
}

fn malformed<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = Context::<_, 16, 8>::new();
    for_managers!(1, |M| {
        // Null dereference, zero generation, zero number and dangling refs.
        for root in [0, 1, 2, 3, 5] {
            let mut bad = FREE;
            bad[0] = root;
            let db = store::<B, M, 1, 2, _>(bad);
            let pool = || db.pool_for_worker(0).unwrap();
            let edit = exchange::bind(&db, pool(), NEW, 0).unwrap();
            assert_eq!(edit.run(&mut cx, policy), once(Err(Error::InvalidRef)));
            assert_eq!(Inspect::<B>::snapshot(), bad);
            // install replaces the bad root without traversing it.
            let put = install::bind(&db, pool(), NEW).unwrap();
            assert_eq!(put.run(&mut cx, policy), once(Ok(ZERO)));
            assert_eq!(db.into_values(), [5, 0, 5, 2, 20, 0, 0, 0]);
        }

        // A manager advertising a live node or an invalid number must
        // fail without changing the live record or the bad metadata.
        for word in [1, 2] {
            let mut bad = LIVE;
            bad[7] = word;
            let db = store::<B, M, 1, 2, _>(bad);
            let pool = || db.pool_for_worker(0).unwrap();
            let put = install::bind(&db, pool(), NEW).unwrap();
            assert_eq!(put.run(&mut cx, policy), once(Err(Error::InvalidRef)));
            assert_eq!(Inspect::<B>::snapshot(), bad);
            let read = peek::bind(&db, pool(), true).unwrap();
            assert_eq!(read.run(&mut cx, policy), once(Ok(OLD)));
            assert_eq!(db.into_values(), bad);
        }
    });

    for_managers!(4, |M| {
        let mut model = Allocator::<4, 1>::new(M::SCHEME);
        model.allocate(0).unwrap();
        let mut pushed = model.clone();
        pushed.allocate(0).unwrap();
        pushed.links[1][0] = model.code(0);
        // Number 0, number 5, generation 0, free target, wrong generation.
        for link in [8, 13, 1, 10, 17] {
            model.links[0][0] = link;
            let mut values = [[1, 10], [0, 0], [0, 0], [0, 0]];
            let bad = model.payload_cells::<22, 2>(0, model.code(0), 0, &values);
            let db = store::<B, M, 4, 1, _>(bad);
            let pool = || db.pool_for_worker(0).unwrap();
            let take = pop::bind(&db, pool()).unwrap();
            assert_eq!(take.run(&mut cx, policy), once(Err(Error::InvalidRef)));
            assert_eq!(Inspect::<B>::snapshot(), bad);
            let put = prepend::bind(&db, pool(), NEW).unwrap();
            assert_eq!(put.run(&mut cx, policy), once(Ok(1)));
            pushed.links[0][0] = link;
            values[1] = [NEW.id, NEW.value];
            assert_eq!(
                db.into_values(),
                pushed.payload_cells(0, pushed.code(1), 0, &values)
            );
        }
    });
}

#[test]
fn malformed_roots_links_and_manager_entries_leave_the_store_intact() {
    malformed::<GlobalLock>();
    malformed::<Tl2>();
    malformed::<Norec>();
}
