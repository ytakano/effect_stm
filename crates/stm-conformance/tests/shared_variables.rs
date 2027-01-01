//! Exercise value locals in generated transactions and the independent model.
#![forbid(unsafe_code)]

use stm::{Fault, Policy, containers::Failure};
use stm_backends::SsStm;
use stm_reference::containers::{Failure as ModelFailure, Model, Observer, Value, Value::U32};

macro_rules! fixture {
    ($($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const SOURCE: &str = stringify!($($dsl)*);
    };
}

fixture! {
    pub mod integers {
        pub shared { cell: u32 = 0 }
        pub transaction total(n: u32, input: u32, cancel: bool) -> u64 {
            local { sum: u64 = 0u64, seen: bool = false, count: u32 = 0 }
            write(cell, input);
            for i in 0..bounded(n, 4) {
                if i == 1 { seen = true; }
                let old = count;
                count = count + 1;
                sum = sum + cast::<u64>(input) + cast::<u64>(old);
            }
            if cancel { abort(12); }
            if seen { write(cell, count); }
            sum
        }
        pub transaction narrow(x: u32) -> u8 {
            local { v: u8 = 1u8 }
            write(cell, x);
            v = v + cast::<u8>(x);
            v
        }
        pub transaction get() -> u32 { read(cell) }
    }
}

fn policy(n: u32) -> Policy {
    Policy::max_attempts(1).unwrap().with_instruction_budget(n)
}

#[derive(Default)]
struct Meter(u32);

impl Observer for Meter {
    fn tick(&mut self) -> Result<(), ModelFailure> {
        self.0 += 1;
        Ok(())
    }
    fn operation(
        &mut self,
        _: &stm_ir::containers::Store,
        _: stm_ir::containers::Operation,
        _: &[&Value],
        _: &Result<Value, ModelFailure>,
    ) -> Result<(), ModelFailure> {
        // Only single-word shared accesses in this fixture.
        self.tick()
    }
}

#[test]
fn multiple_values_snapshot_and_charge_only_executed_transfers() {
    use integers::*;
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let tx = &module.transactions[0];
    let get = &module.transactions[2];
    assert_eq!(
        (tx.local_words, tx.bounds.reads, tx.bounds.writes),
        (0, 0, 1)
    );
    let mut cx = Context::<SsStm>::new();
    for n in 0..=5 {
        for cancel in [false, true] {
            let x = u32::MAX;
            let expected = if n > 4 {
                Err(Fault::OutOfBounds)
            } else if cancel {
                Err(Fault::Aborted(12))
            } else {
                Ok((0..n).map(|i| u64::from(i) + u64::from(x)).sum::<u64>())
            };
            let cell = if expected.is_err() {
                0
            } else if n >= 2 {
                n
            } else {
                x
            };
            let mut model = Model::new(&module.store)
                .with_initial(vec![vec![U32(0)]])
                .unwrap();
            let mut meter = Meter::default();
            let args = [U32(n), U32(x), Value::Bool(cancel)];
            assert_eq!(
                model.run_observed(&tx.args, &tx.code, &args, &mut meter),
                expected.map(Value::U64).map_err(ModelFailure::Stm)
            );
            assert_eq!(model.run(&get.args, &get.code, &[]), Ok(U32(cell)));
            let k = meter.0;
            assert!(k <= total::K);
            for budget in [0, k - 1, k, k + 1, total::K - 1, total::K, total::K + 1] {
                for metered in [true, false] {
                    let db = Stm::<SsStm>::new().unwrap();
                    let call = total::bind(&db, n, x, cancel).unwrap();
                    let result = if metered {
                        call.run_metered(&mut cx, policy(budget))
                    } else {
                        call.run(&mut cx, policy(budget))
                    };
                    let want = if budget < k {
                        Err(Fault::Budget)
                    } else {
                        expected
                    };
                    assert_eq!(
                        result.result,
                        want.map_err(Failure::Stm),
                        "n={n} k={k} budget={budget}"
                    );
                    assert_eq!(db.into_values().cell, if budget < k { 0 } else { cell });
                }
            }
        }
    }
}

#[test]
fn failed_conversion_and_addition_discard_writes_and_reset_values() {
    use integers::*;
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = Context::<SsStm>::new();
    for (x, want) in [
        (256, Err(Fault::Arithmetic)),
        (255, Err(Fault::Arithmetic)),
        (7, Ok(8)),
    ] {
        let result = narrow::bind(&db, x)
            .unwrap()
            .run(&mut cx, policy(narrow::K));
        assert_eq!(result.result, want.map_err(Failure::Stm));
        assert_eq!(
            get::bind(&db).unwrap().run(&mut cx, policy(get::K)).result,
            Ok(if want.is_ok() { x } else { 0 })
        );
    }
}

macro_rules! check_integer {
    ($name:ident, $ty:ident, $variant:ident) => {
        mod $name {
            use super::*;
            fixture! {
                pub mod sample {
                    pub shared { marker: u32 = 0 }
                    pub transaction add(n:u32, x:$ty, step:$ty) -> $ty {
                        local { current:$ty=x }
                        for i in 0..bounded(n, 4) {
                            if i == 2 { break; }
                            current = current + step;
                        }
                        current
                    }
                }
            }
            #[test]
            fn typed_iteration() {
                use sample::*;
                let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
                let tx = &module.transactions[0];
                let db = Stm::<SsStm>::new().unwrap();
                let mut cx = Context::<SsStm>::new();
                let mut model = Model::new(&module.store)
                    .with_initial(vec![vec![U32(0)]])
                    .unwrap();
                for n in [0, 1, 2, 4, 5] {
                    let expected = if n > 4 {
                        Err(Fault::OutOfBounds)
                    } else {
                        Ok(3 + n.min(2) as $ty)
                    };
                    let call = add::bind(&db, n, 3, 1).unwrap();
                    assert_eq!(
                        call.run(&mut cx, policy(add::K)).result,
                        expected.map_err(Failure::Stm)
                    );
                    let args = [U32(n), Value::$variant(3), Value::$variant(1)];
                    assert_eq!(
                        model.run(&tx.args, &tx.code, &args),
                        expected.map(Value::$variant).map_err(ModelFailure::Stm)
                    );
                }
            }
        }
    };
}

check_integer!(unsigned8, u8, U8);
check_integer!(unsigned16, u16, U16);
check_integer!(unsigned32, u32, U32);
check_integer!(unsigned64, u64, U64);
check_integer!(signed8, i8, I8);
check_integer!(signed16, i16, I16);
check_integer!(signed32, i32, I32);
check_integer!(signed64, i64, I64);
