//! G02-G04 for the exact I20 requests and physical layouts.
use super::*;
use crate::images::pool_eval as dsl;
#[path = "../../pool_eval/model.rs"]
mod oracle;
use oracle::{MAX, Op, State};
use stm::segmented::SegmentedPolicy;

fn scenarios<M: SegmentedPolicy>(mut check: impl FnMut(&State, Op)) {
    use Op::*;
    let mut state = State::new(M::POLICY, 4);
    for op in [Init, Peek, Pop(0), Push(0, 1), Peek]
        .into_iter()
        .chain((1..7).flat_map(|w| [Push(w, w + 1), Pop(w)]))
    {
        check(&state, op);
        let _ = state.apply(op, 0, OWNER);
    }
    for id in 2..255 {
        state.apply(Push(6, id), 0, OWNER).unwrap();
    }
    // Only one free node remains. A success now touches the last bitmap
    // leaf and, for worker lists, skips an empty preferred list.
    for op in [Push(6, u32::MAX), Push(0, 256), Pop(6), Pop(0)] {
        check(&state, op);
        let _ = state.apply(op, 0, OWNER);
    }
}

macro_rules! check {
    ($state:ident,$op:ident,$m:ty,$policy:expr,$name:ident $(,$arg:expr)*) => {{
        type Bounds = dsl::$name::Bounds<$m>;
        type Shape = SegmentedPool<4,64,$m,dsl::Node>;
        let d = Definition::for_policy(
            include_str!("../../../../stm-workloads/src/pool_eval.rs"),
            stringify!($name), Bounds::PROGRAM_HASH, Bounds::K,
            vec![Input::SegmentedPool{base:0,owner:OWNER},$(Input::Scalar($arg)),*],
            $policy,
        );
        assert_eq!(d.program().pool_policy(), $policy);
        assert_eq!(d.program().effects().read_bound(), Bounds::READ_BOUND);
        assert_eq!(d.program().effects().write_bound(), Bounds::WRITE_BOUND);
        let initial = $state.image();
        let (_, outcome, cells, _) = model::segmented::<34,15,MAX>(
            d.program(), &d.inputs, 0, &Case::new(initial, ()));
        let mut expected = $state.clone();
        let result = expected.apply($op, 0, OWNER).map(Output::U32).map_err(|err| match err {
            SegmentedError::Stm(e) => SegmentedFailure::Fault(aot::fault(e)),
            SegmentedError::PoolExhausted { owner, required } => SegmentedFailure::PoolExhausted { owner, required },
            SegmentedError::Poisoned => unreachable!(),
        });
        assert_eq!(outcome.result, result);
        assert_eq!(cells, expected.image());
        let observed = sweep_with::<Shape,MAX,_,_,Flat<MAX>,34,15>(
            d, initial, 4, 0, dsl::Context::<GlobalLock,34,15>::new(),
            |db,cx,p| dsl::fixture::$name(db, dsl::fixture::pool(db) $(,$arg)*).unwrap().run(cx,p),
            Output::U32);
        let bounds = (Bounds::K, Bounds::READ_BOUND, Bounds::WRITE_BOUND);
        eprintln!("I20 {:?} {:?} K/R/W={bounds:?} observed={observed:?}", $policy, $op);
    }};
}

macro_rules! specialize {
    ($m:ty, $policy:expr) => {
        scenarios::<$m>(|state, op| match op {
            Op::Init => check!(state, op, $m, $policy, init),
            Op::Push(0, id) => check!(state, op, $m, $policy, push0, id),
            Op::Pop(0) => check!(state, op, $m, $policy, pop0),
            Op::Push(1, id) => check!(state, op, $m, $policy, push1, id),
            Op::Pop(1) => check!(state, op, $m, $policy, pop1),
            Op::Push(2, id) => check!(state, op, $m, $policy, push2, id),
            Op::Pop(2) => check!(state, op, $m, $policy, pop2),
            Op::Push(3, id) => check!(state, op, $m, $policy, push3, id),
            Op::Pop(3) => check!(state, op, $m, $policy, pop3),
            Op::Push(4, id) => check!(state, op, $m, $policy, push4, id),
            Op::Pop(4) => check!(state, op, $m, $policy, pop4),
            Op::Push(5, id) => check!(state, op, $m, $policy, push5, id),
            Op::Pop(5) => check!(state, op, $m, $policy, pop5),
            Op::Push(6, id) => check!(state, op, $m, $policy, push6, id),
            Op::Pop(6) => check!(state, op, $m, $policy, pop6),
            Op::Peek => check!(state, op, $m, $policy, peek),
            _ => unreachable!(),
        });
    };
}

#[test]
fn pool_eval_budgets_and_conflicts() {
    // The flat fixture, reference and generated path copy a 2,580-word image.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            use stm_ir::PoolPolicy;
            specialize!(stm::FreeList, PoolPolicy::FreeList);
            specialize!(stm::Indexed, PoolPolicy::Indexed);
            specialize!(stm::WorkerFreeList<7>, PoolPolicy::WorkerFreeList(7));
            specialize!(stm::Bitmap, PoolPolicy::Bitmap);
            specialize!(stm::HierarchicalBitmap, PoolPolicy::HierarchicalBitmap);
        })
        .unwrap()
        .join()
        .unwrap();
}
