//! Whole array values cross the DSL boundary without exposing scratch references.
#![forbid(unsafe_code)]

use stm::{Backend, Fault, Policy, containers::Failure};
use stm_backends::{GlobalLock, Norec, SsStm, Tl2};
use stm_reference::containers::{Failure as ModelFailure, Model, Observer, Value};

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

fixture! {
    pub mod fixed {
        pub shared {
            q: Queue<[u16; 3], 1>,
            d: Deque<[u16; 3], 2>,
        }
        pub transaction back(v: [u16; 3]) -> u32 { d.push_back(v); d.len() }
        pub transaction front(n: u16) -> u32 {
            d.push_front([n, n + 1u16, n + 2u16]);
            d.len()
        }
        pub transaction first() -> [u16; 3] { d.peek_front() }
        pub transaction last() -> [u16; 3] { d.peek_back() }
        pub transaction take() -> [u16; 3] { d.pop_front() }
        pub transaction undo() -> [u16; 3] { d.pop_back() }
        pub transaction send() -> [u16; 3] { d.move_to(q); q.peek_front() }
        pub transaction recv() -> [u16; 3] { q.pop_front() }
    }
}

fn logical(v: [u16; 3]) -> Value {
    Value::Array(v.into_iter().map(Value::U16).collect())
}

fn ring<B: Backend>(metered: bool) {
    use fixed::*;
    let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&m.store);
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    macro_rules! compare {
        ($op:ident, $map:expr, $expected:expr $(, $arg:expr => $input:expr)*) => {{
            let tx = m.transactions.iter().find(|t| t.name == stringify!($op)).unwrap();
            assert_eq!(tx.program_hash(&m.store), $op::PROGRAM_HASH);
            let expected = model.run(&tx.args, &tx.code, &[$($input),*]).map_err(|e| match e {
                ModelFailure::Full => Failure::Full,
                ModelFailure::Empty => Failure::Empty,
                _ => panic!("unexpected failure: {e:?}"),
            });
            let call = $op::bind(&db, $($arg),*).unwrap();
            let p = policy($op::K);
            let result = if metered { call.run_metered(&mut cx,p) } else { call.run(&mut cx,p) }.result;
            assert_eq!(result, $expected);
            assert_eq!(result.map($map), expected);
        }};
    }
    let a = [1, 2, 3];
    let b = [7, 8, u16::MAX];
    compare!(take, logical, Err(Failure::Empty));
    compare!(back, Value::U32, Ok(1), b => logical(b));
    compare!(front, Value::U32, Ok(2), 1 => Value::U16(1));
    compare!(first, logical, Ok(a));
    compare!(last, logical, Ok(b));
    compare!(back, Value::U32, Err(Failure::Full), a => logical(a));
    compare!(send, logical, Ok(a));
    compare!(send, logical, Err(Failure::Full));
    compare!(take, logical, Ok(b));
    compare!(recv, logical, Ok(a));
    compare!(back, Value::U32, Ok(1), a => logical(a));
    compare!(back, Value::U32, Ok(2), b => logical(b));
    compare!(undo, logical, Ok(b));
    let values = db.into_values();
    assert!(values.d().eq([a]));
    assert_eq!(values.q().len(), 0);
}

#[test]
fn both_ends_wrap_and_failed_move_restores_source() {
    for metered in [true, false] {
        ring::<GlobalLock>(metered);
        ring::<Tl2>(metered);
        ring::<Norec>(metered);
        ring::<SsStm>(metered);
    }
}

mod construction {
    use super::*;
    fixture! {
        pub mod arrays {
            pub enum Mode { Yes, No }
            pub shared { src: Queue<u32, 2>, dst: Deque<[u32; 3], 1> }
            fn identity(v: [u32; 3]) -> [u32; 3] { v }
            pub transaction choose(input: [u32; 3], mode: Mode) -> [u32; 3] {
                let chosen = match mode {
                    Mode::Yes => { identity(input) },
                    Mode::No => { [1, 2, 3] },
                };
                or_else({check(false); input}, {chosen})
            }
            pub transaction repeat(x: u32) -> [u32; 3] {
                src.push_back(x);
                dst.push_back([src.pop_front(); 3]);
                dst.pop_back()
            }
            pub transaction ordered() -> [u32; 3] {
                src.push_back(5);
                src.push_back(6);
                [src.pop_front(), src.pop_front(), src.len()]
            }
        }
    }

    #[derive(Default)]
    struct Meter(u32);
    impl Observer for Meter {
        fn tick(&mut self) -> Result<(), ModelFailure> {
            self.0 += 1;
            Ok(())
        }
    }

    #[test]
    fn helper_match_and_choice_charge_only_selected_transfers() {
        use arrays::*;
        let m = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
        let tx = &m.transactions[0];
        let db = Stm::<SsStm>::new().unwrap();
        let mut cx = Context::<SsStm>::new();
        for (tag, mode, want) in [(0, Mode::Yes, [9; 3]), (1, Mode::No, [1, 2, 3])] {
            let mut meter = Meter::default();
            let inputs = [
                Value::Array(vec![Value::U32(9); 3]),
                Value::Enum {
                    id: 0,
                    tag,
                    fields: vec![],
                },
            ];
            let expected =
                Model::new(&m.store).run_observed(&tx.args, &tx.code, &inputs, &mut meter);
            assert_eq!(
                expected,
                Ok(Value::Array(want.into_iter().map(Value::U32).collect()))
            );
            assert!(meter.0 <= choose::K);
            let call = choose::bind(&db, [9; 3], mode).unwrap();
            assert_eq!(
                call.run_metered(&mut cx, policy(meter.0 - 1)).result,
                Err(Failure::Stm(Fault::Budget))
            );
            assert_eq!(call.run_metered(&mut cx, policy(meter.0)).result, Ok(want));
            assert_eq!(call.run(&mut cx, policy(choose::K)).result, Ok(want));
        }
    }

    #[test]
    fn repeat_evaluates_once_and_literal_evaluates_left_to_right() {
        use arrays::*;
        let db = Stm::<Tl2>::new().unwrap();
        let mut cx = Context::<Tl2>::new();
        assert_eq!(
            repeat::bind(&db, 17)
                .unwrap()
                .run_metered(&mut cx, policy(repeat::K))
                .result,
            Ok([17; 3])
        );
        assert_eq!(
            ordered::bind(&db)
                .unwrap()
                .run_metered(&mut cx, policy(ordered::K))
                .result,
            Ok([5, 6, 0])
        );
        let values = db.into_values();
        assert_eq!(values.src().len() + values.dst().len(), 0);
    }
}

#[path = "shared_arrays/growth.rs"]
mod growth;
#[path = "shared_arrays/local.rs"]
mod local;
