use std::num::NonZeroU32;
use stm_ir::{
    Argument, Expression::*, Instruction::*, PoolPolicy, Program, Record, StructDef, Type, Value,
    Values,
};
use stm_reference::{Input, InputError, Output, Store, run_typed};
use stm_spi::Fault;

#[derive(Default)]
struct Trace {
    began: usize,
    reads: Vec<usize>,
    writes: Vec<(usize, u32)>,
    aborted: Option<Fault>,
    committed: bool,
    instructions: u32,
}
impl Store for Trace {
    fn instruction(&mut self) {
        self.instructions += 1;
    }
    fn begin(&mut self) -> Result<(), Fault> {
        self.began += 1;
        Ok(())
    }
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.reads.push(slot);
        Ok(slot as u32)
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.writes.push((slot, value));
        Ok(())
    }
    fn abort(&mut self, why: Fault) {
        self.aborted = Some(why);
    }
    fn commit(&mut self) -> Result<(), Fault> {
        self.committed = true;
        Ok(())
    }
}

#[test]
fn independent_offsets_and_budget_for_every_word_of_the_last_node() {
    let p = Program {
        arguments: vec![Argument::TypedArena(2, 2, 0)],
        instructions: vec![
            Let(0, Node(0, Value::Constant(1))),
            Let(1, NodeValue(0, Value::Register(0), None)),
            ReadNode { dst: 2, slot: 1 },
            Let(4, NodeValue(0, Value::Register(0), None)),
            WriteNode {
                slot: 4,
                value: Value::Record(0),
            },
            Return(Value::Register(2)),
        ],
    }
    .verify_values(
        PoolPolicy::FreeList,
        Type::U32,
        Values {
            definitions: vec![StructDef {
                name: "Pair".into(),
                fields: vec![("a".into(), Type::U32), ("b".into(), Type::U32)],
            }]
            .into(),
            records: vec![Record {
                pc: 3,
                id: 0,
                fields: vec![(0, Value::Register(3)), (1, Value::Register(2))].into(),
            }],
            ..Values::default()
        },
    )
    .unwrap();
    let call =
        |input, trace: &mut Trace, budget| run_typed(&p, &[input], trace, NonZeroU32::MIN, budget);
    let mut trace = Trace::default();
    assert_eq!(
        call(Input::Array(1), &mut trace, 8),
        Err(InputError::Type(0))
    );
    assert_eq!(trace.began, 0);
    for budget in 0..=9 {
        let mut trace = Trace::default();
        let out = call(Input::Arena(3), &mut trace, budget).unwrap();
        assert_eq!(
            trace.reads,
            [8, 9][..budget.saturating_sub(2).min(2) as usize]
        );
        assert_eq!(
            trace.writes,
            [(8, 9), (9, 8)][..budget.saturating_sub(5).min(2) as usize]
        );
        assert_eq!(trace.instructions, budget.min(8));
        assert_eq!(trace.began, 1);
        if budget < 8 {
            assert_eq!(out.result, Err(Fault::Budget));
            assert_eq!(trace.aborted, Some(Fault::Budget));
            assert!(!trace.committed);
        } else {
            assert_eq!(out.result, Ok(Output::U32(8)));
            assert_eq!(trace.aborted, None);
            assert!(trace.committed);
        }
    }
    // Even a malformed host binding must not wrap into a different region.
    assert_eq!(
        call(Input::Arena(usize::MAX), &mut trace, 8)
            .unwrap()
            .result,
        Err(Fault::OutOfBounds)
    );
    assert!(trace.reads.is_empty());
    assert!(trace.writes.is_empty());
}
