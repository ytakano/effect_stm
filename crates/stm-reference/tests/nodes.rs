use std::num::NonZeroU32;
use stm_ir::{
    Argument, Expression::*, Instruction::*, PoolPolicy, Program, Record, StructDef, Type, Value,
    Values,
};
use stm_reference::{Input, InputError, Output, Scalar, Store, run_typed};
use stm_spi::Fault;

#[derive(Default)]
struct Trace {
    began: usize,
    initial: Vec<(usize, u32)>,
    reads: Vec<usize>,
    fail_read: Option<usize>,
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
        if self.fail_read == Some(slot) {
            return Err(Fault::ReadFull);
        }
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

// Last of two nodes with D=2, base 3. Pool root 6 is number 2, generation 1.
// The u32 field follows a two-word integer, so its offset differs from its ordinal.
fn mixed(pool: bool, field: Option<u8>) -> (stm_ir::VerifiedProgram, Input, usize, Trace) {
    use Value::Register as R;
    let (argument, input, base, root) = if pool {
        (
            Argument::TypedPool(2, 2, 0),
            Input::Pool { base: 3, worker: 0 },
            17,
            6,
        )
    } else {
        (Argument::TypedArena(2, 2, 0), Input::Arena(3), 14, 2)
    };
    let fields = vec![
        ("first".into(), Type::Bool),
        ("signed".into(), Type::I64),
        ("tag".into(), Type::U32),
        ("second".into(), Type::Bool),
        ("offset".into(), Type::I32),
        ("wide".into(), Type::U64),
    ];
    let mut instructions = vec![
        Let(0, Root(0)),
        Let(1, ReadAt(0)),
        Let(2, NodeValue(0, R(1), field)),
        ReadNode { dst: 3, slot: 2 },
    ];
    let mut records = vec![];
    let result = match field {
        None => {
            records.push(Record {
                pc: 4,
                id: 0,
                fields: (0..6).map(|j| (j, R(j + 3))).collect(),
            });
            records.push(Record {
                pc: 5,
                id: 0,
                fields: vec![
                    (0, Value::Bool(false)),
                    (1, Value::I64(-2)),
                    (2, Value::Constant(7)),
                    (3, Value::Bool(true)),
                    (4, Value::I32(-1)),
                    (5, Value::U64(0x12345678_87654321)),
                ]
                .into(),
            });
            instructions.extend([
                Let(9, NodeValue(0, R(1), None)),
                WriteNode {
                    slot: 9,
                    value: Value::Record(1),
                },
                Return(Value::Record(0)),
            ]);
            Type::Struct(0)
        }
        Some(j) => {
            instructions.push(Return(R(3)));
            fields[usize::from(j)].1
        }
    };
    let p = Program {
        arguments: vec![argument],
        instructions,
    }
    .verify_values(
        PoolPolicy::FreeList,
        result,
        Values {
            definitions: vec![StructDef {
                name: "Data".into(),
                fields,
            }]
            .into(),
            records,
            ..Values::default()
        },
    )
    .unwrap();
    let mut initial = vec![(3, root)];
    if pool {
        initial.push((16, 3));
    }
    initial.extend(
        [1, 0, 1 << 31, 9, 0, 1 << 31, u32::MAX, u32::MAX]
            .into_iter()
            .enumerate()
            .map(|(j, x)| (base + j, x)),
    );
    (
        p,
        input,
        base,
        Trace {
            initial,
            ..Trace::default()
        },
    )
}

#[test]
fn whole_read_store_and_conversions_observe_all_budget_boundaries() {
    for pool in [false, true] {
        let (p, input, base, template) = mixed(pool, None);
        let k = if pool { 47 } else { 35 };
        assert_eq!(p.longest_path() as u32, k);
        let words = [
            0,
            u32::MAX - 1,
            u32::MAX,
            7,
            1,
            u32::MAX,
            0x87654321,
            0x12345678,
        ];
        for budget in 0..=k + 1 {
            let mut store = Trace {
                initial: template.initial.clone(),
                ..Trace::default()
            };
            let outcome = run_typed(
                &p,
                std::slice::from_ref(&input),
                &mut store,
                NonZeroU32::MIN,
                budget,
            )
            .unwrap();
            let mut reads = vec![(2, 3)];
            if pool {
                reads.extend([(4, 16), (7, 16)]);
            }
            let resolve = if pool { 9 } else { 3 };
            reads.extend((0..8).map(|j| (resolve + j as u32 + 1, base + j)));
            if pool {
                // Resolve again, then recheck after all seven extractions.
                reads.extend([(26, 16), (37, 16)]);
            }
            let expected: Vec<_> = reads
                .into_iter()
                .filter_map(|(k, slot)| (k <= budget).then_some(slot))
                .collect();
            assert_eq!(store.reads, expected, "{pool} {budget}");
            let writes: Vec<_> = words
                .iter()
                .enumerate()
                .take(budget.saturating_sub(k - 9) as usize)
                .map(|(i, &w)| (base + i, w))
                .collect();
            assert_eq!(store.writes, writes, "{pool} {budget}");
            assert_eq!(store.instructions, k.min(budget));
            if budget < k {
                assert_eq!(outcome.result, Err(Fault::Budget));
                assert_eq!(store.aborted, Some(Fault::Budget));
                assert!(!store.committed);
            } else {
                assert_eq!(
                    outcome.result,
                    Ok(Output::Struct {
                        id: 0,
                        fields: vec![
                            Scalar::Bool(true),
                            Scalar::I64(i64::MIN),
                            Scalar::U32(9),
                            Scalar::Bool(false),
                            Scalar::I32(i32::MIN),
                            Scalar::U64(u64::MAX),
                        ]
                    })
                );
                assert!(store.committed);
            }
        }
    }
}

#[test]
fn every_requested_read_precedes_all_boolean_checks_and_reconstruction() {
    for pool in [false, true] {
        let (p, input, base, template) = mixed(pool, None);
        let last = if pool { 17 } else { 11 };
        for (offset, check) in [(0, last + 1), (4, last + 2)] {
            for invalid in [2, u32::MAX] {
                let mut initial = template.initial.clone();
                initial.insert(0, (base + offset, invalid));
                for (fail_read, budget, fault) in [
                    (Some(base + 7), check, Fault::ReadFull),
                    (None, check - 1, Fault::Budget),
                    (None, check, Fault::OutOfBounds),
                    (None, u32::MAX, Fault::OutOfBounds),
                ] {
                    let mut store = Trace {
                        initial: initial.clone(),
                        fail_read,
                        ..Trace::default()
                    };
                    let result = run_typed(
                        &p,
                        std::slice::from_ref(&input),
                        &mut store,
                        NonZeroU32::MIN,
                        budget,
                    )
                    .unwrap();
                    assert_eq!(result.result, Err(fault));
                    assert_eq!(store.aborted, Some(fault));
                    assert_eq!(
                        store.instructions,
                        if fail_read.is_some() {
                            last
                        } else {
                            check.min(budget)
                        }
                    );
                    assert!(store.reads.ends_with(&(base..base + 8).collect::<Vec<_>>()));
                    assert!(store.writes.is_empty());
                }
            }
        }
        // A projected read reconstructs only the requested field, without
        // reading or validating unrelated flags.
        for (field, offset, width, expected) in [
            (1, 1, 2, Output::I64(i64::MIN)),
            (2, 3, 1, Output::U32(9)),
            (4, 5, 1, Output::I32(i32::MIN)),
            (5, 6, 2, Output::U64(u64::MAX)),
        ] {
            let (p, input, base, mut store) = mixed(pool, Some(field));
            store.initial.insert(0, (base, 2));
            store.initial.insert(0, (base + 4, u32::MAX));
            let result = run_typed(&p, &[input], &mut store, NonZeroU32::MIN, u32::MAX).unwrap();
            assert_eq!(result.result, Ok(expected));
            let mut reads = if pool { vec![3, 16, 16] } else { vec![3] };
            reads.extend(base + offset..base + offset + width);
            assert_eq!(store.reads, reads);
            assert_eq!(store.instructions as usize, p.longest_path());
        }
    }
}

fn allocate_segmented(s: u32, l: u32, policy: PoolPolicy) -> stm_ir::VerifiedProgram {
    Program {
        arguments: vec![Argument::SegmentedPool(s, l, 1, None)],
        instructions: vec![Let(0, Alloc(0)), Return(Value::Constant(1))],
    }
    .verify_for(policy)
    .unwrap()
}

#[test]
fn segmented_capacity_includes_all_heads_and_even_unused_bands() {
    use PoolPolicy::*;
    for (policy, capacity) in [
        (FreeList, 13 + 3 * 17 * 3),
        (WorkerFreeList(7), 19 + 3 * 17 * 3),
        (Indexed, 13 + 3 * 17 * 4),
        (Bitmap, 13 + 3 * 52),
        (HierarchicalBitmap, 13 + 3 * 53),
    ] {
        let p = allocate_segmented(3, 17, policy);
        for overflow in [false, true] {
            let base = usize::MAX - capacity + usize::from(overflow);
            let mut store = Trace::default();
            let result = stm_reference::run_segmented(
                &p,
                &[Input::SegmentedPool { base, owner: 1 }],
                &mut store,
                NonZeroU32::MIN,
                0,
            );
            if overflow {
                assert_eq!(result, Err(InputError::Type(0)));
                assert_eq!(store.began, 0);
            } else {
                assert_eq!(
                    result.unwrap().result,
                    Err(stm_reference::SegmentedFailure::Fault(Fault::Budget))
                );
                assert_eq!(store.began, 1);
            }
        }
    }
}

#[test]
fn segmented_search_stops_at_the_published_prefix() {
    use PoolPolicy::*;
    // The second leaf, child, index and partition head all point beyond n.
    for (policy, slot, word, reads) in [
        (Bitmap, 64, 0, vec![4, 3, 64]),
        (Bitmap, 64, 1 << 17, vec![4, 3, 64]),
        (HierarchicalBitmap, 65, 2, vec![4, 3, 65]),
        (HierarchicalBitmap, 65, 0, vec![4, 3, 65]),
        (Indexed, 64, 18, vec![4, 3, 64]),
        (WorkerFreeList(3), 2, 19, vec![4, 3, 2]),
    ] {
        let p = allocate_segmented(3, 17, policy);
        let mut store = Trace {
            initial: vec![(4, 1), (3, 1), (slot, word)],
            ..Trace::default()
        };
        let result = stm_reference::run_segmented(
            &p,
            &[Input::SegmentedPool { base: 0, owner: 42 }],
            &mut store,
            NonZeroU32::MIN,
            256,
        )
        .unwrap();
        assert_eq!(
            result.result,
            Err(stm_reference::SegmentedFailure::Fault(Fault::InvalidRef))
        );
        assert_eq!(store.reads, reads);
        assert!(store.writes.is_empty());
    }
}

#[test]
fn full_worker_number_selects_a_partition_before_wrapping() {
    let p = allocate_segmented(3, 1, PoolPolicy::WorkerFreeList(3));
    for worker in [0, 1, 2, usize::MAX - 1, usize::MAX] {
        let mut store = Trace {
            initial: vec![
                (4, 3),
                (3, 2),
                (2, 1),
                (13, 0),
                (14, 3),
                (15, 0),
                (17, 0),
                (21, 0),
                (23, 0),
            ],
            ..Trace::default()
        };
        let result = stm_reference::run_segmented_for_worker(
            &p,
            &[Input::SegmentedPool { base: 0, owner: 42 }],
            &mut store,
            NonZeroU32::MIN,
            256,
            worker,
        )
        .unwrap();
        assert_eq!(result.result, Ok(Output::U32(1)));
        let expected = match worker % 3 {
            0 => vec![4, 3, 2, 15, 17],
            1 => vec![4, 3, 13, 14, 21, 23],
            _ => vec![4, 3, 14, 21, 23],
        };
        assert_eq!(store.reads, expected);
    }
}
