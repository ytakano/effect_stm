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
