//! End-to-end checks using only public layouts and typed handles.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;

use stm::{Backend, Error, Policy, Report};
use stm_workloads::explicit::{layout, nodes, pools, ring};

fn policy() -> Policy {
    Policy::max_attempts(4).unwrap()
}

fn once<T: std::fmt::Debug + Eq>(report: Report<T>, expected: Result<T, Error>) {
    assert_eq!(report.result, expected);
    assert_eq!((report.attempts, report.conflicts), (1, 0));
}

macro_rules! fixed_pool {
    ($backend:ty, $single:ident, $mixed:ident) => {{
        let make = || pools::Stm::<$backend>::with_layout(pools::$single::empty()).unwrap();
        let db = make();
        let other = make();
        let mut cx = pools::Context::<$backend, 16, 16>::new();
        assert_eq!(
            pools::put::bind(&db, other.nodes(), 1).err(),
            Some(Error::ForeignStore)
        );
        let handle = || db.pool_for_worker(usize::MAX);
        let put = |x| pools::put::bind(&db, handle(), x).unwrap();
        let take = || pools::take::bind(&db, db.nodes()).unwrap();
        let peek = || pools::peek::bind(&db, db.nodes()).unwrap();
        once(take().run(&mut cx, policy()), Err(Error::WouldBlock));
        once(put(42).run(&mut cx, policy()), Ok(1));
        once(put(99).run(&mut cx, policy()), Err(Error::WouldBlock));
        for mode in 1..=7 {
            let error = match mode {
                6 => Error::Aborted(7),
                7 => Error::WouldBlock,
                _ => Error::InvalidRef,
            };
            let call = pools::cycle::bind(&db, handle(), mode).unwrap();
            once(call.run(&mut cx, policy()), Err(error));
            once(peek().run(&mut cx, policy()), Ok(42));
        }
        let call = pools::cycle::bind(&db, handle(), 0).unwrap();
        once(call.run(&mut cx, policy()), Ok(0));
        once(take().run(&mut cx, policy()), Ok(0));
        once(put(123).run(&mut cx, policy()), Ok(1));
        once(take().run(&mut cx, policy()), Ok(123));

        // Fixed regions straddle the pool. An overflow after writing both
        // the node and the array must also give back the allocation.
        let make = || {
            layout::Stm::<$backend>::with_layout(layout::$mixed {
                items: [3, 4, 5],
                count: [6],
            })
            .unwrap()
        };
        let db = make();
        let other = make();
        let mut cx = layout::Context::<$backend, 16, 16>::new();
        let call = |n| {
            layout::mixed::bind(
                &db,
                db.pool_for_worker(1),
                db.items().array(),
                db.count().at(0).unwrap(),
                n,
            )
            .unwrap()
        };
        assert_eq!(
            layout::mixed::bind(
                &db,
                db.nodes(),
                other.items().array(),
                db.count().at(0).unwrap(),
                42
            )
            .err(),
            Some(Error::ForeignStore)
        );
        once(
            call(u32::MAX).run(&mut cx, policy()),
            Err(Error::Arithmetic),
        );
        let check =
            layout::regular::bind(&db, db.items().array(), db.count().at(0).unwrap()).unwrap();
        once(check.run(&mut cx, policy()), Ok(11));
        once(call(41).run(&mut cx, policy()), Ok(41));
        once(call(42).run(&mut cx, policy()), Ok(42));
        once(call(43).run(&mut cx, policy()), Err(Error::WouldBlock));
        once(
            layout::clear::bind(&db, db.nodes())
                .unwrap()
                .run(&mut cx, policy()),
            Ok(0),
        );
        assert_eq!(
            db.into_values(),
            layout::$mixed {
                items: [3, 4, 42],
                count: [43]
            }
        );
    }};
}

fn pools_for<B: Backend>() {
    fixed_pool!(B, Single, Mixed);
    fixed_pool!(B, SingleWorkers, MixedWorkers);
    fixed_pool!(B, SingleBitmap, MixedBitmap);
    fixed_pool!(B, SingleHierarchy, MixedHierarchy);
}

#[test]
fn fixed_pools_preserve_generation_and_rollback_for_every_policy() {
    backends::for_backends!(B => pools_for::<B>());
}

fn list_for<B: Backend>() {
    let mut init = nodes::List {
        nodes: nodes::ArenaInit {
            root: Some(31),
            nodes: [nodes::ListNodeInit {
                value: 0,
                next: None,
            }; 32],
        },
    };
    init.nodes.nodes[31] = nodes::ListNodeInit {
        value: 11,
        next: Some(0),
    };
    init.nodes.nodes[0].value = 22;
    let make = |list| nodes::Stm::<B>::with_layout(list);
    for invalid in [32, u32::MAX] {
        let mut bad = init.clone();
        bad.nodes.root = Some(invalid);
        assert_eq!(make(bad).err(), Some(Error::OutOfBounds));
        let mut bad = init.clone();
        // Check links even in unreachable nodes.
        bad.nodes.nodes[17].next = Some(invalid);
        assert_eq!(make(bad).err(), Some(Error::OutOfBounds));
    }
    let db = make(init.clone()).unwrap();
    let other = make(init.clone()).unwrap();
    assert_eq!(
        nodes::pop_front::bind(&db, other.nodes()).err(),
        Some(Error::ForeignStore)
    );
    let mut cx = nodes::Context::<B, 16, 4>::new();
    let pop = || nodes::pop_front::bind(&db, db.nodes()).unwrap();
    once(
        nodes::contains8::bind(&db, db.nodes(), 22)
            .unwrap()
            .run(&mut cx, policy()),
        Ok(1),
    );
    once(
        nodes::swap_front::bind(&db, db.nodes())
            .unwrap()
            .run(&mut cx, policy()),
        Ok(1),
    );
    once(pop().run(&mut cx, policy()), Ok(22));
    once(pop().run(&mut cx, policy()), Ok(11));
    once(pop().run(&mut cx, policy()), Err(Error::WouldBlock));
    init.nodes.root = None;
    init.nodes.nodes[31].next = None;
    assert_eq!(db.into_values(), init);
}

#[test]
fn list_roots_and_links_are_checked_zero_based_indices() {
    backends::for_backends!(B => list_for::<B>());
}

stm::stm_module! {
    pub mod table {
        pub struct Entry { delta: i64, enabled: bool }
        pub layout Archive { items: Fixed<2, Entry> }
        pub transaction copy(a: Array<2, Entry>) -> Entry {
            write(a[1], read(a[0]));
            read(a[1])
        }
        pub layout Records {
            entries: Fixed<4, Entry>,
            nodes: Arena<2, u32>,
            count: Fixed<1, u64>,
        }

        pub transaction change(a: Array<2,Entry>, x: Var<Entry>, count: Var<u64>,
                               nodes: Arena<2,u32>, i: u32, stop: bool) -> Entry {
            let root = read(nodes.root);
            write(nodes[root], read(nodes[root]) + 1);
            write(count, read(count) + 1u64);
            check(same_slot(a[i],x));
            write(a[i], Entry { delta: read(x).delta - 1i64, enabled: true });
            if stop { abort(11); }
            read(x)
        }
    }
}

fn records_for<B: Backend>() {
    let old = table::Entry {
        delta: 0,
        enabled: false,
    };
    let new = table::Entry {
        delta: -1,
        enabled: true,
    };
    let mut initial = table::Records {
        entries: [old; 4],
        nodes: table::ArenaInit {
            root: Some(1),
            nodes: [5, 8],
        },
        count: [u32::MAX.into()],
    };
    let db = table::Stm::<B>::with_layout(initial.clone()).unwrap();
    let other = table::Stm::<B>::with_layout(initial.clone()).unwrap();
    let mut cx = table::Context::<B, 10, 6>::new();
    let entries = db.entries();
    for start in [3, 4, usize::MAX] {
        assert_eq!(entries.slice::<2>(start).err(), Some(Error::OutOfBounds));
    }
    assert_eq!(entries.slice::<0>(0).err(), Some(Error::OutOfBounds));
    assert_eq!(entries.slice::<5>(0).err(), Some(Error::OutOfBounds));
    assert_eq!(entries.at(4).err(), Some(Error::OutOfBounds));
    let bind = |owner: &table::RecordsStore<B>| {
        table::change::bind(
            &db,
            entries.slice::<2>(2).unwrap(),
            owner.entries().at(3).unwrap(),
            db.count().at(0).unwrap(),
            db.nodes(),
            1,
            false,
        )
        .err()
    };
    assert_eq!(bind(&other), Some(Error::ForeignStore));
    let call = |i, stop| {
        table::change::bind(
            &db,
            entries.slice::<2>(2).unwrap(),
            entries.at(3).unwrap(),
            db.count().at(0).unwrap(),
            db.nodes(),
            i,
            stop,
        )
        .unwrap()
    };
    once(
        call(0, false).run(&mut cx, policy()),
        Err(Error::WouldBlock),
    );
    once(
        call(2, false).run(&mut cx, policy()),
        Err(Error::OutOfBounds),
    );
    once(
        call(u32::MAX, false).run(&mut cx, policy()),
        Err(Error::OutOfBounds),
    );
    once(
        call(1, true).run(&mut cx, policy()),
        Err(Error::Aborted(11)),
    );
    once(
        call(1, false).run(&mut cx, policy().with_instruction_budget(3)),
        Err(Error::Budget),
    );
    let mut short = table::Context::<B, 10, 5>::new();
    once(
        call(1, false).run(&mut short, policy()),
        Err(Error::WriteFull),
    );
    once(call(1, false).run(&mut cx, policy()), Ok(new));
    initial.entries[3] = new;
    initial.count = [1 << 32];
    initial.nodes.nodes[1] = 9;
    assert_eq!(db.into_values(), initial);
}

#[test]
fn multiword_slices_and_arena_writes_commit_together() {
    backends::for_backends!(B => records_for::<B>());
}

#[test]
fn named_ring_wraps_without_an_application_base() {
    use stm_backends::Tl2;
    let mut init = ring::Ring {
        queue: [0; 256],
        head: [255],
        tail: [255],
    };
    let db = ring::Stm::<Tl2>::with_layout(init.clone()).unwrap();
    let mut cx = ring::Context::<_, 3, 2>::new();
    let head = || db.head().at(0).unwrap();
    let tail = || db.tail().at(0).unwrap();
    let enqueue = ring::enqueue::bind(&db, db.queue().array(), head(), tail(), 42).unwrap();
    once(enqueue.run(&mut cx, policy()), Ok(255));
    let dequeue = ring::dequeue::bind(&db, db.queue().array(), head(), tail()).unwrap();
    once(dequeue.run(&mut cx, policy()), Ok(42));
    init.queue[255] = 42;
    init.head = [0];
    init.tail = [0];
    assert_eq!(db.into_values(), init);
}

#[test]
fn a_single_fixed_region_recovers_an_array_of_its_element_type() {
    let item = table::Entry {
        delta: i64::MIN,
        enabled: true,
    };
    let db = table::Stm::<stm_backends::GlobalLock>::with_layout(table::Archive {
        items: [
            item,
            table::Entry {
                delta: 0,
                enabled: false,
            },
        ],
    })
    .unwrap();
    let call = table::copy::bind(&db, db.items().array()).unwrap();
    once(
        call.run(&mut table::Context::<_, 6, 3>::new(), policy()),
        Ok(item),
    );
    let recovered: [table::Entry; 2] = db.into_values();
    assert_eq!(recovered, [item; 2]);
}
