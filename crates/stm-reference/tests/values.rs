use std::num::NonZeroU32;
use stm_ir::{Argument, Expression::*, Instruction::*, PoolPolicy, Program, Type, Value::*};
use stm_reference::{Input, InputError, Output, Store, run_typed};
use stm_spi::Fault;

#[derive(Default)]
struct Model(usize);
impl Store for Model {
    fn begin(&mut self) -> Result<(), Fault> {
        self.0 += 1;
        Ok(())
    }
    fn read(&mut self, _: usize) -> Result<u32, Fault> {
        unreachable!()
    }
    fn write(&mut self, _: usize, _: u32) -> Result<(), Fault> {
        unreachable!()
    }
    fn abort(&mut self, _: Fault) {}
    fn commit(&mut self) -> Result<(), Fault> {
        Ok(())
    }
}

#[test]
fn bool_inputs_checked_before_begin() {
    let p = Program {
        arguments: vec![Argument::Typed(Type::Bool)],
        instructions: vec![
            TypedInline {
                dst: 0,
                end: 3,
                result: Type::Bool,
            },
            Let(1, Not(Scalar(0))),
            Return(Register(1)),
            Return(Register(0)),
        ],
    }
    .verify_typed(PoolPolicy::FreeList, Type::Bool)
    .unwrap();
    let mut store = Model::default();
    let run = |store: &mut Model, args: &[Input], budget| {
        run_typed(&p, args, store, NonZeroU32::MIN, budget)
    };
    assert_eq!(run(&mut store, &[], 4), Err(InputError::Arity));
    assert_eq!(
        run(&mut store, &[Input::Scalar(1)], 4),
        Err(InputError::Type(0))
    );
    assert_eq!(store.0, 0);
    for b in [true, false] {
        assert_eq!(
            run(&mut store, &[Input::Bool(b)], 3).unwrap().result,
            Err(Fault::Budget)
        );
        assert_eq!(
            run(&mut store, &[Input::Bool(b)], 4).unwrap().result,
            Ok(Output::Bool(!b))
        );
    }
}

#[test]
fn struct_input_validation_and_atomic_inline_result() {
    use stm_ir::{Record as Group, StructDef, Values};
    use stm_reference::Scalar::{Bool as Flag, U32};
    let v = Values {
        definitions: vec![StructDef {
            name: "Data".into(),
            fields: vec![("count".into(), Type::U32), ("flag".into(), Type::Bool)],
        }]
        .into(),
        mentions: vec![],
        arms: vec![],
        payloads: vec![],
        records: vec![
            Group {
                pc: 2,
                id: 0,
                fields: vec![(0, Component(0, 0)), (1, Register(2))].into(),
            },
            Group {
                pc: 3,
                id: 0,
                fields: vec![(0, Register(0)), (1, Register(1))].into(),
            },
        ],
    };
    let p = Program {
        arguments: vec![Argument::Typed(Type::Struct(0))],
        instructions: vec![
            TypedInline {
                dst: 0,
                end: 3,
                result: Type::Struct(0),
            },
            Let(2, Not(Component(0, 1))),
            Return(Record(0)),
            Return(Record(1)),
        ],
    }
    .verify_values(PoolPolicy::FreeList, Type::Struct(0), v)
    .unwrap();
    let mut store = Model::default();
    let mut run = |id, fields| {
        run_typed(
            &p,
            &[Input::Struct { id, fields }],
            &mut store,
            NonZeroU32::MIN,
            4,
        )
    };
    for (id, fields) in [
        (1, vec![U32(2), Flag(false)]),
        (0, vec![U32(2)]),
        (0, vec![U32(2), U32(0)]),
        (0, vec![Flag(false), U32(2)]),
    ] {
        assert_eq!(run(id, fields), Err(InputError::Type(0)));
    }
    assert_eq!(
        run(0, vec![U32(2), Flag(false)]).unwrap().result,
        Ok(Output::Struct {
            id: 0,
            fields: vec![U32(2), Flag(true)]
        })
    );
    assert_eq!(store.0, 1);
}

#[test]
fn validate_enum_inputs_before_begin_and_discard_inner_joins_on_early_return() {
    use stm_ir::{Arm, Definitions, EnumDef, StructDef, TypeDef, Values};
    use stm_reference::Scalar::{Bool as Flag, U32};
    let ty = Type::Enum(0);
    let definition = |name: &str| {
        TypeDef::Enum(EnumDef {
            name: name.into(),
            variants: vec![
                StructDef {
                    name: "Data".into(),
                    fields: vec![("n".into(), Type::U32), ("flag".into(), Type::Bool)],
                },
                StructDef {
                    name: "Stop".into(),
                    fields: vec![],
                },
            ],
        })
    };
    let values = Values {
        definitions: Definitions::new(vec![definition("E"), definition("Other")]),
        arms: vec![
            vec![Arm { tag: 0, start: 1 }, Arm { tag: 1, start: 7 }],
            vec![Arm { tag: 1, start: 3 }, Arm { tag: 0, start: 4 }],
        ],
        payloads: vec![vec![(0, Constant(42)), (1, Bool(false))]],
        ..Values::default()
    };
    let p = Program {
        arguments: vec![Argument::Typed(ty)],
        instructions: vec![
            Match {
                value: Scalar(0),
                id: 0,
                arms: 0,
                end: 9,
                result: Some((9, ty)),
            },
            TypedInline {
                dst: 0,
                end: 6,
                result: ty,
            },
            Match {
                value: Scalar(0),
                id: 0,
                arms: 1,
                end: 5,
                result: Some((3, ty)),
            },
            Yield(Scalar(0)),
            Return(Scalar(0)),
            Return(Register(3)),
            Yield(Register(0)),
            Construct {
                dst: 6,
                id: 0,
                tag: 0,
                fields: 0,
            },
            Yield(Register(6)),
            CopyEnum {
                dst: 12,
                id: 0,
                value: Register(9),
            },
            Return(Register(12)),
        ],
    }
    .verify_values(PoolPolicy::FreeList, ty, values)
    .unwrap();
    assert_eq!((p.longest_path(), p.registers().len()), (8, 15));
    let mut store = Model::default();
    let run =
        |store: &mut Model, input, budget| run_typed(&p, &[input], store, NonZeroU32::MIN, budget);
    for (id, tag, fields) in [
        (0, 2, vec![]),
        (0, usize::MAX, vec![]),
        (1, 0, vec![U32(4), Flag(true)]),
        (usize::MAX, 0, vec![U32(4), Flag(true)]),
        (0, 1, vec![U32(1)]),
        (0, 0, vec![U32(3)]),
        (0, 0, vec![Flag(false), U32(4)]),
        (0, 0, vec![U32(1), U32(0)]),
        (0, 0, vec![U32(1), Flag(true), U32(1)]),
    ] {
        assert_eq!(
            run(&mut store, Input::Enum { id, tag, fields }, 8),
            Err(InputError::Type(0))
        );
    }
    assert_eq!(
        run(
            &mut store,
            Input::Struct {
                id: 0,
                fields: vec![U32(1), Flag(true)]
            },
            8
        ),
        Err(InputError::Type(0))
    );
    assert_eq!(store.0, 0);
    for (tag, fields, result, k) in [
        (0, vec![U32(9), Flag(true)], vec![U32(9), Flag(true)], 7),
        (1, vec![], vec![U32(42), Flag(false)], 5),
    ] {
        for budget in 0..=9 {
            let outcome = run(
                &mut store,
                Input::Enum {
                    id: 0,
                    tag,
                    fields: fields.clone(),
                },
                budget,
            )
            .unwrap();
            let expected = if budget < k {
                Err(Fault::Budget)
            } else {
                Ok(Output::Enum {
                    id: 0,
                    tag: 0,
                    fields: result.clone(),
                })
            };
            assert_eq!(outcome.result, expected);
            assert_eq!((outcome.attempts, outcome.conflicts), (1, 0));
        }
    }
    assert_eq!(store.0, 20);
}

#[test]
fn integer_inputs_require_exact_signedness_and_width_before_begin() {
    let mut store = Model::default();
    let cases = [
        (Type::I32, Input::I32(i32::MIN), Output::I32(i32::MIN)),
        (Type::I64, Input::I64(i64::MIN), Output::I64(i64::MIN)),
        (Type::U64, Input::U64(u64::MAX), Output::U64(u64::MAX)),
    ];
    for (ty, input, output) in &cases {
        let p = Program {
            arguments: vec![Argument::Typed(*ty)],
            instructions: vec![Return(Scalar(0))],
        }
        .verify_typed(PoolPolicy::FreeList, *ty)
        .unwrap();
        for (other, wrong, _) in &cases {
            if other != ty {
                let old = store.0;
                assert_eq!(
                    run_typed(
                        &p,
                        std::slice::from_ref(wrong),
                        &mut store,
                        NonZeroU32::MIN,
                        1
                    ),
                    Err(InputError::Type(0)),
                );
                assert_eq!(store.0, old);
            }
        }
        assert_eq!(
            run_typed(
                &p,
                std::slice::from_ref(input),
                &mut store,
                NonZeroU32::MIN,
                1
            )
            .unwrap()
            .result
            .as_ref(),
            Ok(output)
        );
    }
    assert_eq!(store.0, 3);
}

#[test]
fn wide_computations_check_mathematical_results_after_budget() {
    use Fault::Arithmetic;
    let cases = [
        (
            CheckedMul(U64(u64::MAX), U64(u64::MAX)),
            Type::U64,
            Err(Arithmetic),
        ),
        (CheckedNeg(I32(i32::MIN)), Type::I32, Err(Arithmetic)),
        (
            CheckedRem(I64(i64::MIN), I64(-1)),
            Type::I64,
            Err(Arithmetic),
        ),
        (
            CheckedDiv(I32(i32::MIN), I32(-1)),
            Type::I32,
            Err(Arithmetic),
        ),
        (CheckedDiv(I64(1), I64(0)), Type::I64, Err(Arithmetic)),
        (CheckedDiv(I64(-7), I64(3)), Type::I64, Ok(Output::I64(-2))),
        (CheckedRem(I64(-7), I64(3)), Type::I64, Ok(Output::I64(-1))),
        (
            CheckedCast(Type::U32, U64(1 << 32)),
            Type::U32,
            Err(Arithmetic),
        ),
        (
            CheckedCast(Type::I64, U64(u64::MAX)),
            Type::I64,
            Err(Arithmetic),
        ),
        (CheckedCast(Type::U64, I32(-1)), Type::U64, Err(Arithmetic)),
        (
            CheckedShr(I64(i64::MIN), Constant(63)),
            Type::I64,
            Ok(Output::I64(-1)),
        ),
        (
            CheckedShl(I64(1), Constant(63)),
            Type::I64,
            Ok(Output::I64(i64::MIN)),
        ),
        (
            CheckedShl(I32(i32::MIN), Constant(1)),
            Type::I32,
            Ok(Output::I32(0)),
        ),
        (
            CheckedShr(U64(u64::MAX), Constant(63)),
            Type::U64,
            Ok(Output::U64(1)),
        ),
        (CheckedShl(U64(0), Constant(64)), Type::U64, Err(Arithmetic)),
    ];
    for (op, ty, expected) in cases {
        let p = Program {
            arguments: vec![],
            instructions: vec![Let(0, op), Return(Register(0))],
        }
        .verify_typed(PoolPolicy::FreeList, ty)
        .unwrap();
        for budget in 0..=3 {
            let actual =
                run_typed(&p, &[], &mut Model::default(), NonZeroU32::MIN, budget).unwrap();
            let exhausted = budget == 0 || (budget == 1 && expected.is_ok());
            let result = if exhausted {
                Err(Fault::Budget)
            } else {
                expected.clone()
            };
            assert_eq!(actual.result, result, "{op:?} at budget {budget}");
        }
    }
}
