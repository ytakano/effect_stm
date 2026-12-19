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
    initial: Vec<(usize, u32)>,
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
        Ok(self
            .writes
            .iter()
            .rev()
            .chain(&self.initial)
            .find(|&&(at, _)| at == slot)
            .map_or(slot as u32, |&(_, value)| value))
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

fn pool(code: Vec<stm_ir::Instruction>, records: Vec<Record>) -> stm_ir::VerifiedProgram {
    Program {
        arguments: vec![Argument::TypedPool(2, 2, 0)],
        instructions: code,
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
            records,
            ..Values::default()
        },
    )
    .unwrap()
}

// Root at 2 points to node two of generation one. Its state is at 9,
// value at 10 and 11, links at 12 and 13, and the free head is at 14.
fn run_pool(p: &stm_ir::VerifiedProgram, budget: u32) -> (Trace, Result<Output, Fault>) {
    let mut trace = Trace {
        initial: vec![(2, 6), (9, 3), (14, 0)],
        ..Trace::default()
    };
    let input = Input::Pool {
        base: 2,
        worker: usize::MAX,
    };
    let out = run_typed(p, &[input], &mut trace, NonZeroU32::MIN, budget).unwrap();
    assert_eq!((out.attempts, out.conflicts), (1, 0));
    assert_eq!(trace.committed, out.result.is_ok());
    assert_eq!(trace.aborted, out.result.as_ref().err().copied());
    (trace, out.result)
}

#[test]
fn typed_pool_bills_state_before_words_and_revalidates_before_writes() {
    use Value::{Record as Group, Register as R};
    let p = pool(
        vec![
            Let(0, Root(0)),
            Let(1, ReadAt(0)),
            Let(2, NodeValue(0, R(1), None)),
            ReadNode { dst: 3, slot: 2 },
            Let(5, NodeValue(0, R(1), None)),
            WriteNode {
                slot: 5,
                value: Group(0),
            },
            Return(R(3)),
        ],
        vec![Record {
            pc: 5,
            id: 0,
            fields: vec![(0, R(4)), (1, R(3))].into(),
        }],
    );
    for budget in 0..=22 {
        let (trace, result) = run_pool(&p, budget);
        let reads = [2, 4, 7, 10, 11, 13, 17]
            .into_iter()
            .take_while(|&k| k <= budget)
            .count();
        assert_eq!(trace.reads, [2, 9, 9, 10, 11, 9, 9][..reads]);
        assert_eq!(
            trace.writes,
            [(10, 11), (11, 10)][..budget.saturating_sub(18).min(2) as usize]
        );
        assert_eq!(trace.instructions, budget.min(21));
        assert_eq!(
            result,
            if budget < 21 {
                Err(Fault::Budget)
            } else {
                Ok(Output::U32(10))
            }
        );
    }
}

#[test]
fn reusing_the_destination_number_in_the_rhs_invalidates_the_pending_write() {
    use Value::{Constant, Register as R};
    let p = pool(
        vec![
            Let(0, Root(0)),
            Let(1, ReadAt(0)),
            Let(2, NodeValue(0, R(1), Some(1))),
            Free(0, R(1)),
            Let(3, Alloc(0)),
            WriteNode {
                slot: 2,
                value: Constant(77),
            },
            Return(Constant(1)),
        ],
        vec![],
    );
    for budget in 32..=36 {
        let (trace, result) = run_pool(&p, budget);
        assert_eq!(trace.reads, [2, 9, 9, 9, 14, 14, 9, 12, 9]);
        assert_eq!(
            trace.writes,
            [
                (9, 2),
                (12, 0),
                (14, 2),
                (14, 0),
                (9, 5),
                (10, 0),
                (11, 0),
                (12, 0),
                (13, 0),
            ]
        );
        assert_eq!(trace.instructions, budget.min(33));
        assert_eq!(
            result,
            Err(if budget == 32 {
                Fault::Budget
            } else {
                Fault::InvalidRef
            })
        );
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
