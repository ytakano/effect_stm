//! Compare indexed access with the logical sequence, including failed operations.
#![forbid(unsafe_code)]

use stm::{Backend, Fault, Policy, containers::Failure};
use stm_backends::{GlobalLock, Norec, SsStm, Tl2};
use stm_reference::containers::{Failure as ModelFailure, Model, Value};

fn policy(budget: u32) -> Policy {
    Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(budget)
}

macro_rules! fixture {
    ($($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const SOURCE: &str = stringify!($($dsl)*);
    };
}

fn reference(
    module: &stm_compiler::containers::Module,
    model: &mut Model<'_>,
    name: &str,
    hash: u64,
    args: &[Value],
) -> Result<Value, Failure> {
    let tx = module.transactions.iter().find(|t| t.name == name).unwrap();
    assert_eq!(tx.program_hash(&module.store), hash);
    model.run(&tx.args, &tx.code, args).map_err(|e| match e {
        ModelFailure::Stm(fault) => Failure::Stm(fault),
        ModelFailure::Full => Failure::Full,
        ModelFailure::Empty => Failure::Empty,
        ModelFailure::PoolExhausted => Failure::PoolExhausted,
        _ => panic!("unexpected model failure: {e:?}"),
    })
}

fixture! {
    pub mod fixed {
        pub struct Site { tag: u8, peer: u64 }
        pub shared { d: Deque<[Site; 2], 2>, single: Deque<Site, 1> }
        pub transaction add(v: [Site; 2]) -> u32 { d.push_back(v); d.len() }
        pub transaction drop_first() -> [Site; 2] { d.pop_front() }
        pub transaction patch(i: u32, j: u32, x: u64) -> Site {
            write(d[i][j].peer, x);
            read(d[i][j])
        }
        pub transaction swap(i: u32, j: u32, x: Site) -> [Site; 2] {
            let saved = read(d[i]);
            write(d[i][j], x);
            write(d[i], [read(d[i][j]); 2]);
            saved
        }
        pub transaction after_pop() -> [Site; 2] {
            write(d[0], d.pop_front());
            read(d[0])
        }
        pub transaction plain(x: Site) -> Site {
            single.push_front(x);
            write(single[0].peer, read(single[0].peer) + 1u64);
            let saved = read(single[0]);
            write(single[0], x);
            saved
        }
    }
}

fn fixed_ring<B: Backend>(metered: bool) {
    use fixed::*;
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&m.store);
    let site = |s: Site| Value::Struct {
        id: 0,
        fields: vec![Value::U8(s.tag), Value::U64(s.peer)],
    };
    let array = |v: [Site; 2]| Value::Array(v.into_iter().map(site).collect());
    macro_rules! compare {
        ($op:ident, $map:expr, $expected:expr $(, $arg:expr => $input:expr)*) => {{
            let call = $op::bind(&db, $($arg),*).unwrap();
            let p = policy($op::K);
            let result = if metered { call.run_metered(&mut cx, p) } else { call.run(&mut cx, p) }.result;
            assert_eq!(result, $expected);
            assert_eq!(result.map($map), reference(&m, &mut model, stringify!($op), $op::PROGRAM_HASH, &[$($input),*]));
        }};
    }
    let a = Site {
        tag: 7,
        peer: 1 << 48,
    };
    let b = Site { tag: 9, peer: 0 };
    let pair = [a, b];
    let err = Err(Failure::Stm(Fault::OutOfBounds));
    // The right-hand pop fails before the outer index is checked.
    compare!(after_pop, array, Err(Failure::Empty));
    compare!(plain, site, Ok(Site { tag: 7, peer: a.peer + 1 }), a => site(a));
    compare!(patch, site, err, 0 => Value::U32(0), 0 => Value::U32(0), 5 => Value::U64(5));
    compare!(add, Value::U32, Ok(1), pair => array(pair));
    compare!(after_pop, array, Err(Failure::Stm(Fault::OutOfBounds)));
    compare!(drop_first, array, Ok(pair));
    compare!(add, Value::U32, Ok(1), pair => array(pair));
    compare!(add, Value::U32, Ok(2), pair => array(pair));
    for (i, j) in [(2, 0), (1, 2), (u32::MAX, 1), (0, u32::MAX)] {
        compare!(patch, site, err, i => Value::U32(i), j => Value::U32(j), 5 => Value::U64(5));
    }
    let updated = Site {
        tag: b.tag,
        peer: u64::MAX,
    };
    compare!(patch, site, Ok(updated), 1 => Value::U32(1), 1 => Value::U32(1), u64::MAX => Value::U64(u64::MAX));
    compare!(swap, array, Ok([a, updated]), 1 => Value::U32(1), 0 => Value::U32(0), b => site(b));
    compare!(after_pop, array, Ok(pair));
    let image = db.into_values();
    assert!(image.d().eq([pair]));
    assert!(image.single().eq([a]));
}

#[test]
fn fixed_wrap_projections_and_argument_order() {
    for metered in [false, true] {
        fixed_ring::<SsStm>(metered);
        fixed_ring::<Tl2>(metered);
        fixed_ring::<GlobalLock>(metered);
        fixed_ring::<Norec>(metered);
    }
}

stm::stm_module! {
    pub mod words {
        pub shared { d: Deque<[u32; 1], 1> }
        pub transaction seed() -> u32 { d.push_back([10; 1]); d.len() }
        pub transaction change(x: u32) -> u32 {
            let old = read(d[0][0]);
            write(d[0][0], x);
            old
        }
    }
}

#[test]
fn exact_budget_for_single_word_access_and_reuse_after_abort() {
    use words::*;
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = Context::<SsStm>::new();
    assert_eq!(
        seed::bind(&db)
            .unwrap()
            .run(&mut cx, policy(seed::K))
            .result,
        Ok(1)
    );
    let call = change::bind(&db, 20).unwrap();
    assert_eq!(
        call.run_metered(&mut cx, policy(change::K - 1)).result,
        Err(Failure::Stm(Fault::Budget))
    );
    assert_eq!(call.run_metered(&mut cx, policy(change::K)).result, Ok(10));
    assert!(db.into_values().d().eq([[20]]));
}

mod growth {
    use super::*;
    use stm::spi::SegmentedBackend;

    fixture! {
        pub mod chain {
            pub shared {
                #[growable(initial = 24)]
                d: Deque<u32, 24>,
                queue: Queue<u32, 1>,
                #[growable] other: Deque<u32, 2>,
            }
            fn value(i: u32) -> u32 { read(d[i]) }
            pub transaction front(x: u32) -> u32 { d.push_front(x); d.len() }
            pub transaction back(x: u32) -> u32 { d.push_back(x); d.len() }
            pub transaction remove() -> u32 { d.pop_front() }
            pub transaction undo() -> u32 { d.pop_back() }
            pub transaction inspect(i: u32) -> u32 { value(i) }
            pub transaction shift(x: u32) -> u32 {
                let old = d.pop_front();
                d.push_back(old);
                write(d[0], x);
                let next = value(0);
                d.push_front(d.pop_back());
                value(1) + next
            }
            pub transaction send() -> u32 { d.move_to(queue); d.len() }
            pub transaction receive() -> u32 {
                queue.move_to(other);
                other.move_to(d);
                value(d.len() - 1)
            }
        }
    }

    fn check<B: SegmentedBackend>() {
        use chain::*;
        let builder = Stm::<B>::hosted(stm_host::Host);
        let bytes = builder.maximum_bytes().unwrap();
        let db = builder.budget(bytes).new().unwrap();
        let mut cx = Context::<B>::new();
        let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let mut model = Model::new(&m.store);
        let mut expected = std::collections::VecDeque::new();
        macro_rules! check {
            ($op:ident $(, $x:expr)*) => {{
                let expected = reference(&m, &mut model, stringify!($op), $op::PROGRAM_HASH, &[$(Value::U32($x)),*]);
                let actual = $op::bind(&db, $($x),*).unwrap().run_metered(&mut cx, policy($op::K)).result;
                assert_eq!(actual.map(Value::U32), expected, "{}", stringify!($op));
                actual
            }}
        }
        assert_eq!(check!(inspect, 0), Err(Failure::Stm(Fault::OutOfBounds)));
        // Fill the first node from both ends so that it later becomes a
        // full interior node with a nonzero head. Both ends can be partial.
        for v in 1..=24 {
            if v <= 3 || v == 9 || v == 10 {
                expected.push_front(v);
                assert_eq!(check!(front, v), Ok(v));
            } else {
                expected.push_back(v);
                assert_eq!(check!(back, v), Ok(v));
            }
        }
        assert_eq!(check!(back, 25), Err(Failure::Full));
        // Repeated moves rotate the directory and force ID reuse.
        for round in 0..40 {
            for (i, x) in expected.iter().enumerate() {
                assert_eq!(check!(inspect, i as u32), Ok(*x));
            }
            let x = 100 + round;
            assert_eq!(check!(shift, x), Ok(2 * x));
            expected[1] = x;
            assert_eq!(check!(send), Ok(23));
            assert_eq!(check!(send), Err(Failure::Full));
            assert_eq!(check!(receive), Ok(expected[0]));
            expected.rotate_left(1);
        }
        while !expected.is_empty() {
            if expected.len().is_multiple_of(2) {
                assert_eq!(check!(remove), Ok(expected.pop_front().unwrap()));
            } else {
                assert_eq!(check!(undo), Ok(expected.pop_back().unwrap()));
            }
        }
        assert_eq!(check!(remove), Err(Failure::Empty));
        assert_eq!(check!(front, 77), Ok(1));
        assert_eq!(check!(inspect, 0), Ok(77));
        let image = db.into_values().unwrap();
        assert!(image.d().eq([77]));
        assert_eq!(image.other().len(), 0);
        assert_eq!(image.queue().len(), 0);
    }

    #[test]
    fn partial_ends_rotated_middle_and_cross_pool_moves_match_the_model() {
        check::<SsStm>();
        check::<Tl2>();
    }
}

#[path = "shared_deque_index/graph.rs"]
mod graph_tests;

#[path = "shared_deque_index/reuse.rs"]
mod reuse;
