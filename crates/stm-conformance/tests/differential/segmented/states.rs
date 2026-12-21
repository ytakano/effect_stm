use super::*;
use crate::images::states::{self, Context, State, State::Idle};
use crate::state_values::{INVALID, VALUES, WIDE, input, output};
use stm_ir::PoolPolicy;

// A 14-word header, one generation word and a five-word enum. The last
// cell is the free index or bitmap, or unused for list-based allocation.
type Image = [u32; 21];

#[test]
fn segmented_enum_lifecycle_including_failed_and_retried_attempts() {
    macro_rules! run {
        ($m:ty, $policy:expr, $initial:expr, $tx:ident, $expected:expr $(, $x:expr => $arg:expr)*) => {{
            type Shape = SegmentedPool<1, 1, $m, State>;
            type Bounds = states::$tx::Bounds<$m>;
            let d = Definition::for_policy(
                include_str!("../../../../stm-workloads/src/states.rs"),
                stringify!($tx), Bounds::PROGRAM_HASH, Bounds::K,
                vec![Input::SegmentedPool { base: 0, owner: OWNER }, $($arg),*],
                $policy,
            );
            assert_eq!(d.program().effects().read_bound(), Bounds::READ_BOUND);
            assert_eq!(d.program().effects().write_bound(), Bounds::WRITE_BOUND);
            let initial: Image = $initial;
            let (_, outcome, cells, _) = model::segmented::<12, 12, _>(
                d.program(), &d.inputs, 0, &Case::new(initial, ()),
            );
            assert_eq!(outcome.result, $expected);
            sweep_with::<Shape, _, _, _, Flat<_>, 12, 12>(
                d, initial, 1, 0, Context::<GlobalLock, 12, 12>::new(),
                |db, cx, p| states::fixture::$tx(db, states::fixture::pool(db) $(, $x)*).unwrap().run(cx, p),
                output,
            );
            cells
        }};
    }

    macro_rules! check {
        ($m:ty, $policy:expr, $head:expr) => {{
            let mut empty = [0; 21];
            empty[3..5].copy_from_slice(&[1, 1]);
            empty[$head] = 1;
            let live = run!($m, $policy, empty, start_segment, Ok(output(Idle)), WIDE => input(WIDE));
            let mut image = [0; 21];
            image[0] = 3;
            image[4] = 1;
            image[14] = 3;
            image[15..20].copy_from_slice(&VALUES[0].1);
            assert_eq!(live, image);
            let fault = |f| Err(SegmentedFailure::Fault(f));
            run!($m, $policy, live, renew_segment, fault(Fault::InvalidRef), true => Input::Bool(true));
            let cleared = run!($m, $policy, live, renew_segment, Ok(output(Idle)), false => Input::Bool(false));
            assert_eq!(&cleared[14..], &[5, 0, 0, 0, 0, 0, 0]);
            assert_eq!(cleared[0], 5);
            run!($m, $policy, live, publish_segment, fault(Fault::Aborted(7)),
                Idle => input(Idle), true => Input::Bool(true), true => Input::Bool(true)
            );
            let changed = run!($m, $policy, live, publish_segment, Ok(output(Idle)),
                Idle => input(Idle), true => Input::Bool(true), false => Input::Bool(false)
            );
            image[15..20].fill(0);
            assert_eq!(changed, image);
            image[15..20].copy_from_slice(&INVALID[6]);
            run!($m, $policy, image, publish_segment, fault(Fault::OutOfBounds),
                Idle => input(Idle), false => Input::Bool(false), false => Input::Bool(false)
            );
        }};
    }

    check!(stm::FreeList, PoolPolicy::FreeList, 2);
    check!(stm::WorkerFreeList<1>, PoolPolicy::WorkerFreeList(1), 2);
    check!(stm::Bitmap, PoolPolicy::Bitmap, 20);
    check!(stm::HierarchicalBitmap, PoolPolicy::HierarchicalBitmap, 20);
    check!(stm::Indexed, PoolPolicy::Indexed, 20);
}
