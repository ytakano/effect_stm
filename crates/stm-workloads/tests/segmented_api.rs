//! Type-check the generated paths even when no host backend is linked.
#![forbid(unsafe_code)]

#[path = "segmented_api/mixed.rs"]
mod transactions;
use transactions::mixed;

#[path = "segmented_api/owner.rs"]
mod owner;

macro_rules! assert_api {
    ($feature:literal, $name:ident, $policy:ty, $list:ty) => {
        #[cfg(feature=$feature)]
        #[test]
        fn $name() {
            use mixed::selected::{self, Bounds, Call};
            use stm::{PoolOwner, SegmentedPool};
            // Type-check one-parameter bind, default Call shape and both
            // worker constructors. The owner type remains external.
            fn invoke<O: PoolOwner<Pool = SegmentedPool<3, 17, 2, $policy, mixed::Shape>>>(
                db: &O,
                x: mixed::Shape,
                cx: &mut mixed::Context<O::Backend, 16, 16>,
                policy: stm::Policy,
            ) -> Result<stm::SegmentedReport<bool>, stm::Error> {
                let _: Call<'_, O> = selected::bind::<O>(db, db.tvar(0)?, db.pool(), x)?;
                let call = selected::bind(db, db.tvar(0)?, db.pool_for_worker(usize::MAX), x)?;
                Ok(call.run(cx, policy))
            }
            type MixedOwner = owner::Owner<SegmentedPool<3, 17, 2, $policy, mixed::Shape>>;
            let other = MixedOwner::new(1);
            let invalid = MixedOwner::new(usize::MAX);
            let x = mixed::Shape {
                left: 1,
                right: true,
            };
            assert_eq!(
                selected::bind(&invalid, other.tvar(0).unwrap(), invalid.pool(), x).err(),
                Some(stm::Error::ForeignStore)
            );
            assert_eq!(
                selected::bind(&invalid, invalid.tvar(0).unwrap(), other.pool(), x).err(),
                Some(stm::Error::ForeignStore)
            );
            assert_eq!(
                invoke(
                    &invalid,
                    x,
                    &mut mixed::Context::new(),
                    stm::Policy::max_attempts(1).unwrap()
                ),
                Err(stm::Error::OutOfBounds)
            );
            use stm_workloads::seglist::{self, Record};
            type Shape = SegmentedPool<2, 1, 1, $list, Record>;
            type Db = owner::Owner<Shape>;
            // The whole header fits at this base, but the last segment
            // crosses usize::MAX. Reject before calling begin or owner_id.
            let invalid = Db::new(usize::MAX - 17);
            assert_eq!(
                seglist::sum::bind(&invalid, invalid.pool(), false).err(),
                Some(stm::Error::OutOfBounds)
            );
            assert_eq!((invalid.attempts.get(), invalid.ids.get()), (0, 0));
            let db = Db::new(usize::MAX / 2);
            let handle = db.pool_for_worker(usize::MAX);
            assert_eq!(size_of_val(&handle), 2 * size_of::<usize>());
            let push = seglist::push::bind(&db, handle, Record { left: 1, right: 1 }).unwrap();
            let sum: seglist::sum::Call<'_, Db, Shape> =
                seglist::sum::bind::<Db>(&db, db.pool(), false).unwrap();
            assert_eq!(
                size_of_val(&push),
                3 * size_of::<usize>() + size_of::<Record>()
            );
            assert_eq!(size_of_val(&sum), 4 * size_of::<usize>());
            assert_eq!(db.ids.get(), 0);
            let report = push.run(
                &mut seglist::Context::<owner::Busy, 16, 12>::new(),
                stm::Policy::max_attempts(3).unwrap(),
            );
            assert_eq!((report.attempts, report.conflicts), (3, 3));
            assert_eq!((db.attempts.get(), db.ids.get()), (3, 1));
            assert_ne!(Bounds::<$policy>::PROGRAM_HASH, 0);
            assert!(Bounds::<$policy>::K > Bounds::<$policy>::READ_BOUND);
            assert!(Bounds::<$policy>::K > Bounds::<$policy>::WRITE_BOUND);
        }
    };
}

assert_api!("free-list", free_list, stm::FreeList, stm::FreeList);
assert_api!(
    "worker-free-list",
    worker_lists,
    stm::WorkerFreeList<4>,
    stm::WorkerFreeList<2>
);
assert_api!("bitmap", bitmap, stm::Bitmap, stm::Bitmap);
assert_api!(
    "hierarchical-bitmap",
    hierarchy,
    stm::HierarchicalBitmap,
    stm::HierarchicalBitmap
);
assert_api!("indexed", indexed, stm::Indexed, stm::Indexed);

// Another workspace member can select policies on stm directly. Without an
// explicit workloads feature, unqualified constants may name any of them.
#[test]
fn mixed_bounds_match_a_valid_specialization() {
    use mixed::selected::{K, READ_BOUND, WRITE_BOUND};
    let bounds = (K, READ_BOUND, WRITE_BOUND);
    assert!(
        [
            (55, 16, 16),
            (61, 19, 16),
            (55, 16, 15),
            (62, 17, 17),
            (52, 15, 15)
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
        (8746384112835863707, 52, 15, 15)
    );
}
