//! Match each specialization against the TIR evaluator and a logical stack.
//! Run both success and failure paths across all budgets and fault sites.
use super::*;
use stm_ir::PoolPolicy;
include!("../../segmented_matrix/program.rs");
#[path = "../../segmented_matrix/model.rs"]
mod oracle;
use oracle::{MAX, Op, Scheme, State};
use stack::Pair;

fn pair(n: u32) -> Pair {
    Pair {
        first: n,
        second: !n,
    }
}

fn baseline(d: &Definition, state: &State, worker: usize, op: Op) {
    let case = Case::new(state.image(), ());
    let (_, outcome, image, _) =
        model::segmented::<32, 32, _>(d.program(), &d.inputs, worker, &case);
    let mut after = state.clone();
    let expected = after
        .apply(op, worker, OWNER)
        .map(Output::U32)
        .map_err(|e| match e {
            SegmentedError::Stm(e) => SegmentedFailure::Fault(aot::fault(e)),
            SegmentedError::PoolExhausted { owner, required } => {
                SegmentedFailure::PoolExhausted { owner, required }
            }
            SegmentedError::Poisoned => unreachable!(),
        });
    assert_eq!(outcome.result, expected);
    assert_eq!(image, after.image());
    assert!(image[after.len()..].iter().all(|&w| w == 0));
    after.check_chain(&image);
}

fn stack_cases(scheme: Scheme, mut run: impl FnMut(&State, Op)) {
    let mut state = State::new(scheme, 0, 999, 80);
    let x = pair(17);
    run(&state, Op::Push(x));
    state.reserved = true;
    state.publish();
    run(&state, Op::Push(x));
    state.apply(Op::Push(pair(1)), 0, OWNER).unwrap();
    run(&state, Op::Refill(x, false));
    run(&state, Op::Refill(x, true));
    state.apply(Op::Push(pair(2)), 0, OWNER).unwrap();
    run(&state, Op::Refill(x, true));
    state.reserved = true;
    state.publish();
    run(&state, Op::Push(x));
    state.apply(Op::Push(pair(3)), usize::MAX, OWNER).unwrap();
    run(&state, Op::Stale);
    for b in [false, true] {
        run(&state, Op::Pop(b));
        run(&state, Op::Replace(x, b));
    }
}

fn input(x: Pair) -> Input {
    Input::Struct {
        id: 0,
        fields: vec![Scalar::U32(x.first), Scalar::U32(x.second)],
    }
}

macro_rules! check {
    ($state:ident,$op:ident,$m:ty,$policy:expr,$name:ident $(,$value:expr=>$arg:expr)*)=>{{
        type Bounds = stack::$name::Bounds<$m>;
        let worker=usize::MAX;
        let scheme=$state.scheme;
        let d=Definition::for_policy(
            include_str!("../../segmented_matrix/program.rs"),
            stringify!($name), Bounds::PROGRAM_HASH, Bounds::K,
            vec![Input::SegmentedPool{base:scheme.base(),owner:OWNER},$($arg),*],
            $policy,
        );
        assert_eq!(d.program().pool_policy(),$policy);
        let bounds=(Bounds::K,Bounds::READ_BOUND,Bounds::WRITE_BOUND);
        assert_eq!(d.program().effects().read_bound(),bounds.1);
        assert_eq!(d.program().effects().write_bound(),bounds.2);
        baseline(&d,$state,worker,$op);
        let observed=sweep_with::<SegmentedPool<3,2,$m,stack::Node>,MAX,_,_,Flat<MAX>,32,32>(
            d, $state.image(),$state.k,worker,stack::Context::<GlobalLock,32,32>::new(),
            |db,cx,p| stack::fixture::$name(db,stack::fixture::pool_for_worker(db,worker) $(,$value)*).unwrap().run(cx,p),
            Output::U32);
        eprintln!("segmented {scheme:?} {} K/R/W={bounds:?} observed={observed:?}",stringify!($name));
    }};
}

macro_rules! specialize {
    ($name:ident, $m:ty, $scheme:ident, $policy:expr) => {
        #[test]
        fn $name() {
            stack_cases(Scheme::$scheme, |state, op| match op {
                Op::Push(x) => check!(state,op,$m,$policy,push,x=>input(x)),
                Op::Refill(x,b) => check!(state,op,$m,$policy,refill,x=>input(x),b=>Input::Bool(b)),
                Op::Pop(b) => check!(state,op,$m,$policy,pop,b=>Input::Bool(b)),
                Op::Replace(x,b) => check!(state,op,$m,$policy,replace,x=>input(x),b=>Input::Bool(b)),
                Op::Stale => check!(state,op,$m,$policy,stale),
            });
        }
    };
}

specialize!(free_list, stm::FreeList, List, PoolPolicy::FreeList);
specialize!(indexed, stm::Indexed, Index, PoolPolicy::Indexed);
specialize!(bitmap, stm::Bitmap, Bits, PoolPolicy::Bitmap);
specialize!(
    hierarchy,
    stm::HierarchicalBitmap,
    Hierarchy,
    PoolPolicy::HierarchicalBitmap
);
specialize!(
    workers,
    stm::WorkerFreeList<4>,
    Workers,
    PoolPolicy::WorkerFreeList(4)
);

include!("../../segmented_matrix/words.rs");

// Use identical capacities on both sides, including the insufficient cases.
// Keep the shape and operation names in the log so every maximum is traceable.
macro_rules! sweep_word {
    ($m:ty, $policy:expr, $tx:ident, $image:expr, $expected:expr) => {
        sweep_word!($m, $policy, $tx, $image, $expected, 32, 32)
    };
    ($m:ty, $policy:expr, $tx:ident, $image:expr, $expected:expr, $r:expr, $w:expr) => {{
        type Bounds = words::$tx::Bounds<$m>;
        type Shape = SegmentedPool<1025, 1, $m, words::Node>;
        let d = Definition::for_policy(
            include_str!("../../segmented_matrix/words.rs"),
            stringify!($tx), Bounds::PROGRAM_HASH, Bounds::K,
            vec![Input::SegmentedPool { base: 0, owner: OWNER }],
            $policy,
        );
        assert_eq!(d.program().effects().read_bound(), Bounds::READ_BOUND);
        assert_eq!(d.program().effects().write_bound(), Bounds::WRITE_BOUND);
        let case = Case::new($image, ());
        let (attempts, outcome, cells, _) =
            model::segmented::<$r, $w, _>(d.program(), &d.inputs, 0, &case);
        assert_eq!(outcome.result, $expected);
        let published = case.initial[4] as usize;
        let max = sweep_with::<Shape, _, _, _, Flat<_>, $r, $w>(
            d, case.initial, published, 0, words::Context::<GlobalLock, $r, $w>::new(),
            |db, cx, p| words::fixture::$tx(db, words::fixture::pool(db)).unwrap().run(cx, p),
            Output::U32,
        );
        let bounds = (Bounds::K, Bounds::READ_BOUND as usize, Bounds::WRITE_BOUND as usize);
        let gap = (bounds.0 - max.0, bounds.1 - max.1, bounds.2 - max.2);
        let sites = attempts[0].events.iter().filter(|e| !matches!(e, Event::Abort(_))).count();
        eprintln!(
            "\nsegmented_words {:?} {} K/R/W={bounds:?} observed={max:?} gap={gap:?} published={published} cap={}/{} sites={sites} baseline={:?}",
            $policy, stringify!($tx), $r, $w, outcome.result,
        );
        (attempts, cells, max)
    }};
}

#[test]
fn partial_words_and_propagation_at_the_end_of_the_published_prefix() {
    // 32 live nodes. Number 33 is the only free number. The leaf for
    // that bit lives in segment 32, while all ancestors live in segment 0.
    let invalid = Err(SegmentedFailure::Fault(Fault::InvalidRef));
    macro_rules! cases {
        ($m:ty,$policy:expr,$width:expr) => {{
            let mut cells = [0; 212];
            cells[0] = 2048 + 32;
            cells[3] = 1;
            cells[4] = 33;
            for i in 0..32 {
                cells[14 + i * $width] = 3;
                if i > 0 {
                    cells[16 + i * $width] = 2048 + i as u32;
                }
            }
            let last = 14 + 32 * $width;
            cells[last + 3] = 1;
            if $width == 6 {
                cells[18] = 2;
                cells[19] = 1;
                for slot in [18, 19] {
                    let mut bad = cells;
                    bad[slot] = 4;
                    sweep_word!($m, $policy, take, bad, invalid);
                }
            }
            sweep_word!($m, $policy, take, cells, Ok(Output::U32(1)));
            for bits in [0, 2] {
                let mut bad = cells;
                bad[last + 3] = bits;
                sweep_word!($m, $policy, take, bad, invalid);
            }
            cells[last] = 3;
            cells[last + 2] = cells[0];
            cells[0] = 2048 + 33;
            cells[3] = 0;
            cells[last + 3] = 0;
            if $width == 6 {
                cells[18..20].fill(0);
            }
            sweep_word!($m, $policy, give, cells, Ok(Output::U32(2)));
        }};
    }
    cases!(stm::Bitmap, PoolPolicy::Bitmap, 4);
    cases!(stm::HierarchicalBitmap, PoolPolicy::HierarchicalBitmap, 6);
}

#[test]
fn last_bitmap_leaf_matches_all_budgets_and_log_limits() {
    // Flat fixtures and the reference each copy 4,114 words by value.
    // Give this one sweep a bounded host stack independent of RUST_MIN_STACK.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(long_scan)
        .unwrap()
        .join()
        .unwrap();
}

fn long_scan() {
    // One node and one reserved leaf slot per segment. Only the first
    // segment of each 32-node group owns a leaf, including segment 1024.
    let mut initial = [0; 14 + 1025 * 4];
    initial[0] = 2048 + 1024;
    initial[3] = 1;
    initial[4] = 1025;
    for i in 0..1024 {
        initial[14 + 4 * i] = 3;
        if i > 0 {
            initial[16 + 4 * i] = 2048 + i as u32;
        }
    }
    let last = 14 + 4 * 1024;
    initial[last + 3] = 1;
    let mut committed = initial;
    committed[0] = 2048 + 1025;
    committed[3] = 0;
    committed[last..].copy_from_slice(&[3, 0, initial[0], 0]);

    // Read the table generation, K, F, 33 leaves, the selected state, root and the old root's
    // state. Write the leaf, state, value, link, F and root (link twice).
    let (history, cells, max) = sweep_word!(
        stm::Bitmap,
        PoolPolicy::Bitmap,
        take,
        initial,
        Ok(Output::U32(1)),
        64,
        16
    );
    assert_eq!(cells, committed);
    assert_eq!(max, (words::take::Bounds::<stm::Bitmap>::K, 39, 6));
    let reads = &history[0].reads;
    assert_eq!(reads.len(), 39);
    for i in 0..33 {
        assert_eq!(reads[&(17 + 128 * i)], u32::from(i == 32));
    }
    let (exact, image, exact_max) = sweep_word!(
        stm::Bitmap,
        PoolPolicy::Bitmap,
        take,
        initial,
        Ok(Output::U32(1)),
        39,
        6
    );
    assert_eq!(exact, history);
    assert_eq!(image, committed);
    assert_eq!(exact_max, max);
    let (_, image, short) = sweep_word!(
        stm::Bitmap,
        PoolPolicy::Bitmap,
        take,
        initial,
        Err(SegmentedFailure::Fault(Fault::ReadFull)),
        38,
        6
    );
    assert_eq!(image, initial);
    assert_eq!(short.1, 38);
    let (_, image, short) = sweep_word!(
        stm::Bitmap,
        PoolPolicy::Bitmap,
        take,
        initial,
        Err(SegmentedFailure::Fault(Fault::WriteFull)),
        39,
        5
    );
    assert_eq!(image, initial);
    assert_eq!(short.2, 5);
}
