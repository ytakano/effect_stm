//! Compare both DSLs and both host interpreters against integer bit patterns.
#![forbid(unsafe_code)]

use std::num::NonZeroU32;
use stm::{Error, Fault, Policy};
use stm_backends::GlobalLock;
use stm_reference::{
    Input, Output, Scalar, Store,
    containers::{Model, Value},
};

fn budget(k: u32) -> Policy {
    Policy::max_attempts(1).unwrap().with_instruction_budget(k)
}

struct Empty;
impl Store for Empty {
    fn begin(&mut self) -> Result<(), Fault> {
        Ok(())
    }
    fn read(&mut self, _: usize) -> Result<u32, Fault> {
        panic!("unexpected read")
    }
    fn write(&mut self, _: usize, _: u32) -> Result<(), Fault> {
        panic!("unexpected write")
    }
    fn abort(&mut self, error: Fault) {
        assert_eq!(error, Fault::Budget);
    }
    fn commit(&mut self) -> Result<(), Fault> {
        Ok(())
    }
}

macro_rules! emit {
    ([$($defs:tt)*] [$($direct:tt)*] [$($shared:tt)*] $($body:tt)*) => {
        stm::stm_module! { pub mod direct { $($defs)* $($direct)* $($body)* } }
        stm::stm_module! { pub mod shared { $($defs)* pub shared { dummy: u32 = 0 } $($shared)* $($body)* } }
        pub(super) const DIRECT: &str = stringify!(pub mod direct { $($defs)* $($direct)* $($body)* });
        pub(super) const SHARED: &str = stringify!(pub mod shared { $($defs)* pub shared { dummy: u32 = 0 } $($shared)* $($body)* });
    };
    ([$($defs:tt)*] $($body:tt)*) => {
        emit! { [$($defs)*] [] [] $($body)* }
    };
}

include!("floating_point/vectors.rs");

macro_rules! exercise {
    ($test:ident, $cases:ident, $ty:ident, $variant:ident) => {
        #[test]
        fn $test() {
            use $cases::{DIRECT, SHARED, direct, shared};
            let module = stm_compiler::compile(DIRECT.parse().unwrap()).unwrap();
            let schema = stm_compiler::containers::compile(SHARED.parse().unwrap()).unwrap();
            let mut model = Model::new(&schema.store)
                .with_initial(vec![vec![Value::U32(0)]])
                .unwrap();
            let db = direct::Stm::<GlobalLock>::with_layout(direct::Layout::fixed([0u32])).unwrap();
            let mut cx = direct::Context::<_, 0, 0>::new();
            let table = shared::Stm::<GlobalLock>::new().unwrap();
            let mut scratch = shared::Context::<GlobalLock>::new();
            let p = &module.transactions[0].program;
            let t = &schema.transactions[0];
            assert_eq!(p.program_hash(), direct::calculate::PROGRAM_HASH);
            assert_eq!(
                t.program_hash(&schema.store),
                shared::calculate::PROGRAM_HASH
            );
            $cases::arithmetic(|op, a, b, want| {
                let x = $ty::from_bits(a);
                let y = $ty::from_bits(b);
                let input = [Input::Scalar(op), Input::$variant(a), Input::$variant(b)];
                let args = [Value::U32(op), Value::$variant(a), Value::$variant(b)];
                for k in 0..=direct::calculate::K {
                    let step = stm_reference::run_typed(p, &input, &mut Empty, NonZeroU32::MIN, k)
                        .unwrap();
                    let call = direct::calculate::bind(&db, op, x, y)
                        .unwrap()
                        .run(&mut cx, budget(k));
                    assert_eq!((call.attempts, call.conflicts), (1, 0));
                    if step.result == Err(Fault::Budget) {
                        assert!(k < direct::calculate::K);
                        assert_eq!(call.result, Err(Error::Budget));
                    } else {
                        assert_eq!(step.result, Ok(Output::$variant(want)), "{op} {a:x} {b:x}");
                        assert_eq!(call.result.map($ty::to_bits), Ok(want), "{op} {a:x} {b:x}");
                    }
                }
                assert_eq!(
                    model.run(&t.args, &t.code, &args),
                    Ok(Value::$variant(want))
                );
                let call = shared::calculate::bind(&table, op, x, y).unwrap();
                let policy = budget(shared::calculate::K);
                for r in [
                    call.run(&mut scratch, policy),
                    call.run_metered(&mut scratch, policy),
                ] {
                    assert_eq!((r.attempts, r.conflicts), (1, 0));
                    assert_eq!(r.result.map($ty::to_bits), Ok(want), "{op} {a:x} {b:x}");
                }
            });

            let p = &module.transactions[1].program;
            let t = &schema.transactions[1];
            $cases::comparisons(|a, b, want| {
                let x = $ty::from_bits(a);
                let y = $ty::from_bits(b);
                let input = [Input::$variant(a), Input::$variant(b)];
                let args = [Value::$variant(a), Value::$variant(b)];
                let step = stm_reference::run_typed(
                    p,
                    &input,
                    &mut Empty,
                    NonZeroU32::MIN,
                    direct::compare::K,
                )
                .unwrap();
                assert_eq!(
                    step.result,
                    Ok(Output::Struct {
                        id: p.type_id("Relation").unwrap(),
                        fields: want.into_iter().map(Scalar::Bool).collect(),
                    })
                );
                let direct = direct::compare::bind(&db, x, y)
                    .unwrap()
                    .run(&mut cx, budget(direct::compare::K));
                assert_eq!(flags!(direct.result.unwrap()), want, "{a:x} {b:x}");
                let call = shared::compare::bind(&table, x, y).unwrap();
                let policy = budget(shared::compare::K);
                for r in [
                    call.run(&mut scratch, policy),
                    call.run_metered(&mut scratch, policy),
                ] {
                    assert_eq!(flags!(r.result.unwrap()), want, "{a:x} {b:x}");
                }
                assert_eq!(
                    model.run(&t.args, &t.code, &args),
                    Ok(Value::Struct {
                        id: schema.store.definitions().type_id("Relation").unwrap(),
                        fields: want.into_iter().map(Value::Bool).collect(),
                    })
                );
            });
            assert_eq!(table.into_values().dummy, 0);
        }
    };
}

exercise!(binary32, single, f32, F32Bits);
exercise!(binary64, double, f64, F64Bits);

#[path = "floating_point/literals.rs"]
mod literals;

#[path = "floating_point/aggregates.rs"]
mod aggregates;

#[path = "support/backends.rs"]
mod backends;
#[path = "sequential/inspect.rs"]
mod inspect;

#[path = "floating_point/collections.rs"]
mod collections;
