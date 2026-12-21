//! Real STM protocols with a test-only injection point after each buffered
//! write. Also exercise the generated instruction meter and actual log limits.
#![forbid(unsafe_code)]

#[path = "support/after_write.rs"]
mod after_write;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "sequential/inspect.rs"]
mod inspect;

use after_write::AfterWrite;
use fixture::{Fixture, from_snapshot};
use inspect::Inspect;
use stm::{Backend, ConflictReason, Error, Fault, FreeList, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::{pools, words};
#[path = "support/catalog_calls.rs"]
mod catalog_calls;
#[path = "oracle/catalog.rs"]
pub mod catalog_oracle;
#[path = "oracle/pool.rs"]
pub mod pool_oracle;
#[path = "oracle/samples.rs"]
pub mod sample_oracle;
#[path = "oracle/structures.rs"]
pub mod structure_oracle;
use pool_oracle::{Request, Stack, Strategy, for_managers};

fn once<T>(result: Result<T, Error>) -> Report<T> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

struct Trial<const N: usize, T> {
    report: Report<T>,
    writes: Vec<usize>,
    cells: [u32; N],
    recovered: [u32; N],
}

// Even an unperturbed run may end in a DSL error. Every failing run must
// preserve all cells, then allow a successful call with the same scratch.
fn interrupt<const N: usize, T: Copy + Eq + std::fmt::Debug>(
    initial: [u32; N],
    expected: [u32; N],
    result: Result<T, Error>,
    k: u32,
    run: &dyn Fn(Policy) -> Trial<N, T>,
) {
    let limit = Policy::max_attempts(2).unwrap();
    if result.is_err() {
        assert_eq!(expected, initial);
    }
    after_write::arm(None);
    let baseline = run(limit);
    assert_eq!(baseline.report, once(result));
    assert_eq!(baseline.cells, expected);
    assert_eq!(baseline.recovered, expected);
    let order = baseline.writes;
    assert!(!order.is_empty());

    let mut covered = vec![false; order.len() + 1];
    for budget in 0..=k {
        after_write::arm(None);
        let trial = run(limit.with_instruction_budget(budget));
        assert_eq!(trial.recovered, expected);
        if trial.report.result != Err(Error::Budget) || budget == k {
            assert_eq!(trial.report, once(result));
            assert_eq!(trial.cells, expected);
            assert_eq!(trial.writes, order);
        } else {
            assert_eq!(trial.report, once(Err(Error::Budget)));
            assert_eq!(trial.cells, initial);
            assert!(order.starts_with(&trial.writes));
            covered[trial.writes.len()] = true;
        }
    }
    assert!(
        covered.iter().all(|v| *v),
        "missing budget cut: {covered:?} for {order:?}"
    );

    let last = ConflictReason::WriteLock;
    for index in 1..=order.len() {
        for (fault, report) in [
            (Fault::WriteFull, once(Err(Error::WriteFull))),
            (Fault::Aborted(13), once(Err(Error::Aborted(13)))),
            (
                Fault::Conflict(last),
                Report {
                    result: Err(Error::RetryLimit { last }),
                    attempts: 1,
                    conflicts: 1,
                },
            ),
        ] {
            after_write::arm(Some((index, fault)));
            let trial = run(if report.conflicts == 1 {
                Policy::max_attempts(1).unwrap()
            } else {
                limit
            });
            assert_eq!(trial.writes, order[..index]);
            assert_eq!(trial.report, report);
            assert_eq!(trial.cells, initial);
            assert_eq!(trial.recovered, expected);
        }
        after_write::arm(Some((index, Fault::Conflict(last))));
        let trial = run(limit);
        assert_eq!(trial.writes, [&order[..index], &order].concat());
        assert_eq!(
            trial.report,
            Report {
                result,
                attempts: 2,
                conflicts: 1
            }
        );
        assert_eq!(trial.cells, expected);
        assert_eq!(trial.recovered, expected);
    }
}

macro_rules! boundaries {
    ($backend:ty, $manager:ty, $module:ident::$tx:ident, $l:literal, $worker:expr,
     [$($arg:expr),*], $initial:expr, $expected:expr, $result:expr) => {{
        let initial=$initial;
        let worker=$worker;
        let k=$module::$tx::Bounds::<$manager>::K;
        interrupt(initial,$expected,Ok($result),k,&|policy| {
            let db=from_snapshot(initial, || {
                $module::Stm::<Fixture<AfterWrite<Inspect<$backend>>>,_>::with_typed_pool::<$l, _, $manager>(0).unwrap()
            });
            let mut cx=$module::Context::<_,64,32>::new();
            let mut run=|p| {
                let pool=db.pool_for_worker(worker).unwrap();
                $module::$tx::bind(&db,pool,$($arg),*).unwrap().run(&mut cx,p)
            };
            let report=run(policy);
            let writes=after_write::observed();
            let cells=Inspect::<$backend>::snapshot();
            if report.result.is_err() {
                assert_eq!(run(Policy::max_attempts(1).unwrap()),once(Ok($result)));
            }
            Trial{report,writes,cells,recovered:db.into_values()}
        })
    }};
}

const FULL: [u32; 6] = [3, 0, 3, 37, 0, 0];
const EMPTY: [u32; 6] = [0, 0, 0, 0, 0, 1];
const RELEASED: [u32; 6] = [0, 0, 2, 37, 0, 1];

fn boundaries<B: Backend>() {
    for_managers!(1, |M| {
        boundaries!(B, M, pools::put, 1, usize::MAX, [37], EMPTY, FULL, 1);
        boundaries!(B, M, pools::take, 1, 3, [], FULL, RELEASED, 37);
        boundaries!(B, M, pools::cycle, 1, 11, [0], FULL, [5, 0, 5, 0, 0, 0], 0);
    });
}

fn capacity<B: Backend, const W: usize>() {
    for_managers!(1, |M| {
        let db = pools::Stm::<Inspect<B>, 6>::with_typed_pool::<1, pools::Node, M>(0).unwrap();
        let policy = Policy::max_attempts(3).unwrap();
        let mut cx = pools::Context::<_, 6, W>::new();
        let put = || pools::put::bind(&db, db.pool_for_worker(0).unwrap(), 37).unwrap();
        let report = put().run(&mut cx, policy);
        if W < 5 {
            assert_eq!(report, once(Err(Error::WriteFull)));
            assert_eq!(Inspect::<B>::snapshot(), EMPTY);
            assert_eq!(
                put().run(&mut pools::Context::<_, 6, 5>::new(), policy),
                once(Ok(1))
            );
        } else {
            assert_eq!(report, once(Ok(1)));
        }
        // Reuse the original scratch and read all the values again.
        let peek = pools::peek::bind(&db, db.pool_for_worker(1).unwrap()).unwrap();
        assert_eq!(peek.run(&mut cx, policy), once(Ok(37)));
        assert_eq!(db.into_values(), FULL);
    });
}

fn invalid<B: Backend>() {
    for_managers!(1, |M| {
        let policy = Policy::max_attempts(3).unwrap();
        let mut cx = pools::Context::<Fixture<Inspect<B>>, 6, 6>::new();
        let full = [u32::MAX, 0, u32::MAX, 37, 0, 0];
        let db = from_snapshot(full, || {
            pools::Stm::<_, 6>::with_typed_pool::<1, pools::Node, M>(0).unwrap()
        });
        let cycle = pools::cycle::bind(&db, db.pool_for_worker(0).unwrap(), 0).unwrap();
        assert_eq!(
            cycle.run(&mut cx, policy),
            once(Err(Error::GenerationExhausted))
        );
        assert_eq!(Inspect::<B>::snapshot(), full);
        let take = pools::take::bind(&db, db.pool_for_worker(0).unwrap()).unwrap();
        assert_eq!(take.run(&mut cx, policy), once(Ok(37)));
        let exhausted = [0, 0, u32::MAX - 1, 37, 0, 1];
        assert_eq!(Inspect::<B>::snapshot(), exhausted);
        let put = pools::put::bind(&db, db.pool_for_worker(0).unwrap(), 99).unwrap();
        assert_eq!(
            put.run(&mut cx, policy),
            once(Err(Error::GenerationExhausted))
        );
        assert_eq!(db.into_values(), exhausted);
        for mode in 1..=7 {
            let db = from_snapshot(FULL, || {
                pools::Stm::<_, 6>::with_typed_pool::<1, pools::Node, M>(0).unwrap()
            });
            let expected = match mode {
                6 => Error::Aborted(7),
                7 => Error::WouldBlock,
                _ => Error::InvalidRef,
            };
            let cycle = pools::cycle::bind(&db, db.pool_for_worker(0).unwrap(), mode).unwrap();
            assert_eq!(cycle.run(&mut cx, policy), once(Err(expected)));
            assert_eq!(Inspect::<B>::snapshot(), FULL);
            let peek = pools::peek::bind(&db, db.pool_for_worker(1).unwrap()).unwrap();
            assert_eq!(peek.run(&mut cx, policy), once(Ok(37)));
            assert_eq!(db.into_values(), FULL);
        }
    });
}

fn cases<B: Backend>() {
    boundaries::<B>();
    capacity::<B, 0>();
    capacity::<B, 1>();
    capacity::<B, 2>();
    capacity::<B, 3>();
    capacity::<B, 4>();
    capacity::<B, 5>();
    invalid::<B>();
}

#[test]
fn all_backends_rollback_management_writes_and_reuse_scratch() {
    cases::<GlobalLock>();
    cases::<Tl2>();
    cases::<Norec>();
}

fn exhausted_head<B: Backend>() {
    // L=4 uses three number bits. Only node one has exhausted its 29
    // generation bits. Taking node two would silently skip a failure.
    let cells = [0, 0, 0x3fff_fffe, 73, 2, 0, 0, 3, 0, 0, 4, 0, 0, 0, 1];
    let db = from_snapshot(cells, || {
        pools::Stm::<Fixture<Inspect<B>>, 15>::with_typed_pool::<4, pools::Node, FreeList>(0)
            .unwrap()
    });
    let mut cx = pools::Context::<_, 15, 15>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let put = pools::put4::bind(&db, db.pool_for_worker(2).unwrap(), 90).unwrap();
    assert_eq!(
        put.run(&mut cx, policy),
        once(Err(Error::GenerationExhausted))
    );
    assert_eq!(Inspect::<B>::snapshot(), cells);
    let take = pools::take4::bind(&db, db.pool_for_worker(0).unwrap()).unwrap();
    assert_eq!(take.run(&mut cx, policy), once(Err(Error::WouldBlock)));
    assert_eq!(db.into_values(), cells);
    let mut fresh = cells;
    fresh[2] = 0;
    let db = from_snapshot(fresh, || {
        pools::Stm::<Fixture<Inspect<B>>, 15>::with_typed_pool::<4, pools::Node, FreeList>(0)
            .unwrap()
    });
    let put = pools::put4::bind(&db, db.pool_for_worker(2).unwrap(), 90).unwrap();
    assert_eq!(put.run(&mut cx, policy), once(Ok(1)));
    assert_eq!(
        db.into_values(),
        [9, 0, 3, 90, 0, 0, 0, 3, 0, 0, 4, 0, 0, 0, 2]
    );
}

#[test]
fn an_exhausted_head_does_not_select_another_candidate() {
    exhausted_head::<GlobalLock>();
    exhausted_head::<Tl2>();
    exhausted_head::<Norec>();
}

fn small_logs<B: Backend>() {
    use stm_workloads::layout;
    let policy = Policy::max_attempts(3).unwrap();
    let db = pools::Stm::<Inspect<B>, 15>::with_typed_pool::<4, pools::Node, FreeList>(0).unwrap();
    let put = || pools::put4::bind(&db, db.pool_for_worker(0).unwrap(), 9).unwrap();
    let take = || pools::take4::bind(&db, db.pool_for_worker(1).unwrap()).unwrap();
    let mut few_reads = pools::Context::<_, 3, 5>::new();
    let mut few_writes = pools::Context::<_, 5, 3>::new();
    assert_eq!(
        put().run(&mut few_reads, policy),
        once(Err(Error::ReadFull))
    );
    assert_eq!(
        Inspect::<B>::snapshot(),
        [0, 0, 0, 0, 2, 0, 0, 3, 0, 0, 4, 0, 0, 0, 1]
    );
    assert_eq!(
        take().run(&mut few_reads, policy),
        once(Err(Error::WouldBlock))
    );
    assert_eq!(
        put().run(&mut pools::Context::<_, 4, 5>::new(), policy),
        once(Ok(1))
    );
    assert_eq!(
        take().run(&mut few_writes, policy),
        once(Err(Error::WriteFull))
    );
    assert_eq!(
        Inspect::<B>::snapshot(),
        [9, 0, 3, 9, 0, 0, 0, 3, 0, 0, 4, 0, 0, 0, 2]
    );
    assert_eq!(
        take().run(&mut pools::Context::<_, 5, 4>::new(), policy),
        once(Ok(9))
    );
    assert_eq!(
        db.into_values(),
        [0, 0, 2, 9, 2, 0, 0, 3, 0, 0, 4, 0, 0, 0, 1]
    );

    // The two smaller contexts can both handle a successful peek.
    let one = pools::Stm::<Inspect<B>, 6>::with_typed_pool::<1, pools::Node, FreeList>(0).unwrap();
    let pool = || one.pool_for_worker(0).unwrap();
    assert_eq!(
        pools::put::bind(&one, pool(), 37)
            .unwrap()
            .run(&mut pools::Context::<_, 6, 6>::new(), policy),
        once(Ok(1))
    );
    let peek = || pools::peek::bind(&one, pool()).unwrap();
    assert_eq!(peek().run(&mut few_reads, policy), once(Ok(37)));
    assert_eq!(peek().run(&mut few_writes, policy), once(Ok(37)));
    assert_eq!(one.into_values(), FULL);

    let db =
        layout::Stm::<Inspect<B>, 17>::with_typed_pool::<2, layout::Node, FreeList>(3).unwrap();
    let mut seven = layout::Context::<_, 17, 7>::new();
    let mut six = layout::Context::<_, 17, 6>::new();
    let mut one = layout::Context::<_, 1, 0>::new();
    let mix = || {
        layout::mixed::bind(
            &db,
            db.pool_for_worker(0).unwrap(),
            db.array(0).unwrap(),
            db.tvar(14).unwrap(),
            9,
        )
        .unwrap()
    };
    let sum = |i| layout::regular::bind(&db, db.array(0).unwrap(), db.tvar(i).unwrap()).unwrap();
    assert_eq!(mix().run(&mut seven, policy), once(Err(Error::WriteFull)));
    assert_eq!(
        Inspect::<B>::snapshot(),
        [0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1, 0, 0, 0]
    );
    assert_eq!(sum(14).run(&mut seven, policy), once(Ok(0)));
    assert_eq!(
        mix().run(&mut layout::Context::<_, 17, 8>::new(), policy),
        once(Ok(9))
    );
    let clear = layout::clear::bind(&db, db.pool_for_worker(1).unwrap()).unwrap();
    assert_eq!(clear.run(&mut six, policy), once(Err(Error::WriteFull)));
    assert_eq!(sum(14).run(&mut six, policy), once(Ok(19)));
    assert_eq!(sum(14).run(&mut one, policy), once(Err(Error::ReadFull)));
    assert_eq!(sum(2).run(&mut one, policy), once(Ok(18)));
    assert_eq!(
        db.into_values(),
        [0, 0, 9, 0, 5, 3, 9, 0, 5, 0, 0, 0, 0, 2, 10, 0, 0]
    );
}

#[test]
fn small_logs_recover_after_partial_allocation_and_release() {
    small_logs::<GlobalLock>();
    small_logs::<Tl2>();
    small_logs::<Norec>();
}

// With only the last node free, both operations change all three levels.
// The flat scan must pass 32 empty words to reach that same node.
fn last_word<B: Backend>() {
    for_managers!(1025, |M| {
        let mut model = Stack::<1025>::new(M::SCHEME);
        for _ in 0..1024 {
            model.apply(Request::Put(0)).unwrap();
        }
        let last = model.cells::<3113>(0);
        model.apply(Request::Put(0)).unwrap();
        let full = model.cells::<3113>(0);
        boundaries!(B, M, words::change1025, 1025, 0, [1], last, full, 1);
        model.apply(Request::Take).unwrap();
        let released = model.cells::<3113>(0);
        boundaries!(B, M, words::change1025, 1025, 1, [0], full, released, 0);
    });
}

#[test]
fn rollback_every_update_in_the_last_word_and_both_summaries() {
    last_word::<GlobalLock>();
    last_word::<Tl2>();
    last_word::<Norec>();
}

fn small_bitmap_logs<B: Backend>() {
    use stm::{Bitmap, HierarchicalBitmap};
    let policy = Policy::max_attempts(2).unwrap();
    let mut model = Stack::<1025>::new(Bitmap::SCHEME);
    for _ in 0..1024 {
        model.apply(Request::Put(0)).unwrap();
    }
    let initial = model.cells::<3110>(0);
    let db = from_snapshot(initial, || {
        words::Stm::<Fixture<Inspect<B>>, 3110>::with_typed_pool::<1025, words::Node, Bitmap>(0)
            .unwrap()
    });
    let mut short = words::Context::<_, 32, 16>::new();
    let call =
        |insert| words::change1025::bind(&db, db.pool_for_worker(0).unwrap(), insert).unwrap();
    assert_eq!(call(1).run(&mut short, policy), once(Err(Error::ReadFull)));
    assert_eq!(Inspect::<B>::snapshot(), initial);
    assert_eq!(call(0).run(&mut short, policy), once(Ok(0)));
    model.apply(Request::Take).unwrap();
    assert_eq!(db.into_values(), model.cells(0));

    let mut model = Stack::<1025>::new(HierarchicalBitmap::SCHEME);
    for _ in 0..1024 {
        model.apply(Request::Put(0)).unwrap();
    }
    let initial = model.cells::<3113>(0);
    let db = from_snapshot(initial, || {
        words::Stm::<Fixture<Inspect<B>>, 3113>::with_typed_pool::<
            1025,
            words::Node,
            HierarchicalBitmap,
        >(0)
        .unwrap()
    });
    let call =
        |insert| words::change1025::bind(&db, db.pool_for_worker(0).unwrap(), insert).unwrap();
    // The second and third management writes are separated by the W limit.
    let mut two = words::Context::<_, 16, 2>::new();
    let mut four = words::Context::<_, 16, 4>::new();
    let mut enough = words::Context::<_, 16, 7>::new();
    assert_eq!(call(1).run(&mut two, policy), once(Err(Error::WriteFull)));
    assert_eq!(Inspect::<B>::snapshot(), initial);
    assert_eq!(call(1).run(&mut enough, policy), once(Ok(1)));
    model.apply(Request::Put(0)).unwrap();
    assert_eq!(call(0).run(&mut four, policy), once(Err(Error::WriteFull)));
    assert_eq!(Inspect::<B>::snapshot(), model.cells::<3113>(0));
    // Both contexts must now reach the full-store check. Reopening two
    // leaves then makes the next release fit in the four-entry context.
    assert_eq!(call(1).run(&mut four, policy), once(Err(Error::WouldBlock)));
    assert_eq!(call(1).run(&mut two, policy), once(Err(Error::WouldBlock)));
    for _ in 0..2 {
        assert_eq!(call(0).run(&mut enough, policy), once(Ok(0)));
        model.apply(Request::Take).unwrap();
    }
    assert_eq!(call(0).run(&mut four, policy), once(Ok(0)));
    model.apply(Request::Take).unwrap();
    assert_eq!(db.into_values(), model.cells(0));
}

#[test]
fn read_and_write_capacity_boundaries_in_the_last_words() {
    small_bitmap_logs::<GlobalLock>();
    small_bitmap_logs::<Tl2>();
    small_bitmap_logs::<Norec>();
}

fn circular_scan<B: Backend>() {
    use stm::WorkerFreeList;
    type Lists = WorkerFreeList<4>;
    let mut model = Stack::<4>::new(Lists::SCHEME);
    for x in 1..=3 {
        model.apply_for(3, Request::Put(x)).unwrap();
    }
    let initial = model.cells::<18>(0);
    assert_eq!(&initial[14..], &[0, 0, 3, 0]);
    let db = from_snapshot(initial, || {
        pools::Stm::<Fixture<Inspect<B>>, 18>::with_typed_pool::<4, pools::Node, Lists>(0).unwrap()
    });
    let policy = Policy::max_attempts(3).unwrap();
    let put = |worker| pools::put4::bind(&db, db.pool_for_worker(worker).unwrap(), 41).unwrap();
    let take = || pools::take4::bind(&db, db.pool_for_worker(1).unwrap()).unwrap();
    let mut small = pools::Context::<_, 3, 5>::new();
    let mut four = pools::Context::<_, 18, 4>::new();
    let mut normal = pools::Context::<_, 18, 5>::new();
    // The same small log fails either during the scan or after allocation.
    for worker in [usize::MAX, 2] {
        assert_eq!(
            put(worker).run(&mut small, policy),
            once(Err(Error::ReadFull))
        );
        assert_eq!(Inspect::<B>::snapshot(), initial);
    }
    assert_eq!(put(3).run(&mut four, policy), once(Err(Error::WriteFull)));
    assert_eq!(Inspect::<B>::snapshot(), initial);
    assert_eq!(
        take().run(&mut four, policy),
        once(model.apply_for(1, Request::Take))
    );
    assert_eq!(Inspect::<B>::snapshot(), model.cells::<18>(0));
    for _ in 0..2 {
        assert_eq!(
            put(3).run(&mut normal, policy),
            once(model.apply_for(3, Request::Put(41)))
        );
    }
    let full = model.cells::<18>(0);
    assert_eq!(put(3).run(&mut small, policy), once(Err(Error::ReadFull)));
    assert_eq!(
        put(3).run(&mut normal, policy),
        once(Err(Error::WouldBlock))
    );
    assert_eq!(db.into_values(), full);

    let db = from_snapshot(FULL, || {
        pools::Stm::<Fixture<Inspect<B>>, 6>::with_typed_pool::<1, pools::Node, WorkerFreeList<1>>(
            0,
        )
        .unwrap()
    });
    let peek = pools::peek::bind(&db, db.pool_for_worker(99).unwrap()).unwrap();
    assert_eq!(peek.run(&mut small, policy), once(Ok(37)));
    assert_eq!(db.into_values(), FULL);
}

#[test]
fn circular_scans_preserve_the_failure_reason_and_reuse_logs() {
    circular_scan::<GlobalLock>();
    circular_scan::<Tl2>();
    circular_scan::<Norec>();
}

#[path = "pool_faults/catalog.rs"]
mod catalog_faults;
#[path = "pool_faults/chains.rs"]
mod chain_faults;
#[path = "pool_faults/samples.rs"]
mod samples;
#[path = "pool_faults/structures.rs"]
mod structure_faults;
#[path = "pool_faults/typed_words.rs"]
mod typed_words;
