//! Allocation and release of the only free node in the last bitmap word.
use super::*;
use crate::pool_oracle::Allocator;
#[path = "../support/typed_edge.rs"]
mod edge;
use edge::typed_words::{Context, Reading, Stm, visit};
use edge::{L, N};
use stm::HierarchicalBitmap;

const NEW: Reading = Reading {
    id: u32::MAX,
    value: 42,
};
const FIRST_WORD: usize = 3 + 4 * L;
// The last leaf, the second word of its parent level and the root word.
const PATH: [usize; 3] = [FIRST_WORD + 32, FIRST_WORD + 34, FIRST_WORD + 35];

type Observed<B> = Fixture<AfterWrite<Inspect<B>>>;

fn store<B: Backend, M: stm::PoolPolicy>(
    cells: [u32; N],
) -> Stm<Observed<B>, N, stm::TypedPool<1025, edge::typed_words::Node, M>> {
    from_snapshot(cells, || {
        Stm::<Observed<B>, N>::with_typed_pool::<1025, edge::typed_words::Node, M>(1).unwrap()
    })
}

fn boundaries<B: Backend>() {
    for_managers!(1025, |M| {
        let initial = edge::initial(M::SCHEME, L - 1);
        let mut expected = initial;
        edge::advance(&mut expected, L - 1, NEW);
        interrupt(
            initial,
            expected,
            Ok(NEW),
            visit::Bounds::<M>::K,
            &|policy| {
                let db = store::<B, M>(initial);
                let mut cx = Context::<_, 48, 8>::new();
                let mut run = |p| {
                    // Index 1024 belongs to list 0. Worker 1 visits all four
                    // heads in order (1, 2, 3, 0) before finding that hole.
                    let pool = db.pool_for_worker(1).unwrap();
                    visit::bind(&db, pool, NEW).unwrap().run(&mut cx, p)
                };
                let report = run(policy);
                let writes = after_write::observed();
                let cells = Inspect::<B>::snapshot();
                if report == once(Ok(NEW)) {
                    // The last hole takes every scan and propagation step.
                    assert_eq!(writes.len(), visit::Bounds::<M>::WRITE_BOUND as usize);
                }
                if report.result.is_err() {
                    assert_eq!(run(Policy::max_attempts(1).unwrap()), once(Ok(NEW)));
                }
                Trial {
                    report,
                    writes,
                    cells,
                    recovered: db.into_values(),
                }
            },
        );
    });
}

#[test]
fn rollback_and_retry_at_every_write_in_the_last_word() {
    boundaries::<GlobalLock>();
    boundaries::<Tl2>();
    boundaries::<Norec>();
}

fn capacity<B: Backend, const W: usize>() {
    type M = HierarchicalBitmap;
    let policy = Policy::max_attempts(2).unwrap();
    let initial = edge::initial(M::SCHEME, L - 1);
    let db = store::<B, M>(initial);
    let call = || visit::bind(&db, db.pool_for_worker(0).unwrap(), NEW).unwrap();
    let mut short = Context::<_, 48, W>::new();
    // Repeating the descent must see the original child bits, even when
    // the previous attempt had already buffered their removal.
    for _ in 0..2 {
        after_write::arm(None);
        assert_eq!(call().run(&mut short, policy), once(Err(Error::WriteFull)));
        assert_eq!(after_write::observed(), PATH[..W]);
        assert_eq!(Inspect::<B>::snapshot(), initial);
    }

    // The only transaction in this module needs eight distinct writes.
    // Reuse the short log to detect exhaustion without writing anything.
    let mut model = Allocator::<L, 1>::new(M::SCHEME);
    let mut head = 0;
    for i in 0..L {
        assert_eq!(model.allocate(i), Ok(i));
        model.links[i][0] = head;
        head = model.code(i);
    }
    let full = model.payload_cells(1, head, 0, &[[97, 98]; L]);
    let other = store::<B, M>(full);
    let blocked = visit::bind(&other, other.pool_for_worker(0).unwrap(), NEW).unwrap();
    assert_eq!(
        blocked.run(&mut short, policy),
        once(Err(Error::WouldBlock))
    );
    assert!(after_write::observed().is_empty());
    assert_eq!(other.into_values(), full);

    // The original pool must still support both three-level propagations.
    let mut enough = Context::<_, 48, 8>::new();
    assert_eq!(call().run(&mut enough, policy), once(Ok(NEW)));
    let writes = after_write::observed();
    assert!(writes.starts_with(&PATH) && writes.ends_with(&PATH));
    let mut expected = initial;
    edge::advance(&mut expected, L - 1, NEW);
    assert_eq!(db.into_values(), expected);
}

#[test]
fn log_exhaustion_between_the_three_bitmap_levels() {
    capacity::<GlobalLock, 1>();
    capacity::<GlobalLock, 2>();
    capacity::<Tl2, 1>();
    capacity::<Tl2, 2>();
    capacity::<Norec, 1>();
    capacity::<Norec, 2>();
}
