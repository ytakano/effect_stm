//! Type-check the generated paths even when no host backend is linked.
#![forbid(unsafe_code)]

#[path = "segmented_api/mixed.rs"]
mod transactions;
use transactions::mixed;

#[cfg(any(
    feature = "free-list",
    feature = "worker-free-list",
    feature = "bitmap",
    feature = "hierarchical-bitmap",
    feature = "indexed"
))]
#[path = "segmented_api/owner.rs"]
mod owner;

macro_rules! assert_api {
    ($feature:literal, $name:ident, $policy:ty, $list:ty, $mixed:ident, $layout:ident) => {
        #[cfg(feature=$feature)]
        #[test]
        fn $name() {
            use mixed::selected::{self, Bounds, Call};
            use owner::{Busy, Owner, Probe};
            use stm::{SegmentedPool, segmented::Hosted};
            let make = |probe: Probe| {
                mixed::Stm::<Busy>::with_layout(Hosted(mixed::$mixed::new([0]), probe)).unwrap()
            };
            let other = make(Probe::new(1));
            let bad = Probe::new(usize::MAX);
            let invalid = make(bad.clone());
            let x = mixed::Shape {
                left: 1,
                right: true,
            };
            let _: Call<'_, Owner<SegmentedPool<3, 17, $policy, mixed::Shape>>> =
                selected::bind(&other, other.item().at(0).unwrap(), other.nodes(), x).unwrap();
            assert_eq!(
                selected::bind(&invalid, other.item().at(0).unwrap(), invalid.nodes(), x).err(),
                Some(stm::Error::ForeignStore)
            );
            assert_eq!(
                selected::bind(&invalid, invalid.item().at(0).unwrap(), other.nodes(), x).err(),
                Some(stm::Error::ForeignStore)
            );
            assert_eq!(bad.counts.headers.get(), 0);
            assert_eq!(
                selected::bind(
                    &invalid,
                    invalid.item().at(0).unwrap(),
                    invalid.pool_for_worker(usize::MAX),
                    x
                )
                .err(),
                Some(stm::Error::OutOfBounds)
            );
            assert_eq!((bad.counts.attempts.get(), bad.counts.ids.get()), (0, 0));
            use stm_workloads::seglist::{self, Record};
            type Shape = SegmentedPool<2, 1, $list, seglist::Node>;
            type Db = Owner<Shape>;
            let make = |probe: Probe| {
                seglist::Stm::<Busy>::with_layout(Hosted(seglist::$layout::new(), probe)).unwrap()
            };
            // The header fits, but the last segment crosses usize::MAX.
            let bad = Probe::new(usize::MAX - 17);
            let invalid = make(bad.clone());
            assert_eq!(
                seglist::sum::bind(&invalid, invalid.nodes(), false).err(),
                Some(stm::Error::OutOfBounds)
            );
            assert_eq!((bad.counts.attempts.get(), bad.counts.ids.get()), (0, 0));
            let probe = Probe::new(usize::MAX / 2);
            let db = make(probe.clone());
            let handle = db.pool_for_worker(usize::MAX);
            assert_eq!(size_of_val(&handle), 2 * size_of::<usize>());
            let push = seglist::push::bind(&db, handle, Record { left: 1, right: 1 }).unwrap();
            let sum: seglist::sum::Call<'_, Db, Shape> =
                seglist::sum::bind::<Db>(&db, db.nodes(), false).unwrap();
            assert_eq!(
                size_of_val(&push),
                3 * size_of::<usize>() + size_of::<Record>()
            );
            assert_eq!(size_of_val(&sum), 4 * size_of::<usize>());
            assert_eq!(probe.counts.ids.get(), 0);
            let report = push.run(
                &mut seglist::Context::<Busy, 16, 12>::new(),
                stm::Policy::max_attempts(3).unwrap(),
            );
            assert_eq!((report.attempts, report.conflicts), (3, 3));
            assert_eq!(
                (probe.counts.attempts.get(), probe.counts.ids.get()),
                (3, 1)
            );
            assert_ne!(Bounds::<$policy>::PROGRAM_HASH, 0);
            assert!(Bounds::<$policy>::K > Bounds::<$policy>::READ_BOUND);
            assert!(Bounds::<$policy>::K > Bounds::<$policy>::WRITE_BOUND);
        }
    };
}

assert_api!(
    "free-list",
    free_list,
    stm::FreeList,
    stm::FreeList,
    Mixed,
    List
);
assert_api!(
    "worker-free-list",
    worker_lists,
    stm::WorkerFreeList<4>,
    stm::WorkerFreeList<2>,
    MixedWorkers,
    ListWorkers
);
assert_api!(
    "bitmap",
    bitmap,
    stm::Bitmap,
    stm::Bitmap,
    MixedBitmap,
    ListBitmap
);
assert_api!(
    "hierarchical-bitmap",
    hierarchy,
    stm::HierarchicalBitmap,
    stm::HierarchicalBitmap,
    MixedHierarchy,
    ListHierarchy
);
assert_api!(
    "indexed",
    indexed,
    stm::Indexed,
    stm::Indexed,
    MixedIndexed,
    ListIndexed
);

// Another workspace member can select policies on stm directly. Without an
// explicit workloads feature, unqualified constants may name any of them.
#[test]
fn mixed_bounds_match_a_valid_specialization() {
    use mixed::selected::{K, READ_BOUND, WRITE_BOUND};
    let bounds = (K, READ_BOUND, WRITE_BOUND);
    assert!(
        [
            (53, 17, 14),
            (59, 20, 14),
            (53, 17, 13),
            (60, 18, 15),
            (50, 16, 13)
        ]
        .contains(&bounds),
        "{bounds:?}"
    );
}

#[cfg(feature = "indexed")]
#[test]
fn mixed_indexed_bounds_match_compiler_fixture() {
    type B = mixed::selected::Bounds<stm::Indexed>;
    assert_eq!(
        (B::PROGRAM_HASH, B::K, B::READ_BOUND, B::WRITE_BOUND),
        (4045666594674554380, 50, 16, 13)
    );
}
