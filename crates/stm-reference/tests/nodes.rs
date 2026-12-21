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
        arguments: vec![Argument::TypedPool(2, 0)],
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

// Root at 2 points to node two of generation one. Its state is at 7,
// value at 8 and 9, and the free head is at 10.
fn run_pool(p: &stm_ir::VerifiedProgram, budget: u32) -> (Trace, Result<Output, Fault>) {
    let mut trace = Trace {
        initial: vec![(2, 6), (7, 3), (10, 0)],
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
        assert_eq!(trace.reads, [2, 7, 7, 8, 9, 7, 7][..reads]);
        assert_eq!(
            trace.writes,
            [(8, 9), (9, 8)][..budget.saturating_sub(18).min(2) as usize]
        );
        assert_eq!(trace.instructions, budget.min(21));
        assert_eq!(
            result,
            if budget < 21 {
                Err(Fault::Budget)
            } else {
                Ok(Output::U32(8))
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
    for budget in 30..=34 {
        let (trace, result) = run_pool(&p, budget);
        assert_eq!(trace.reads, [2, 7, 7, 7, 10, 10, 7, 9, 7]);
        assert_eq!(
            trace.writes,
            [(7, 2), (9, 0), (10, 2), (10, 0), (7, 5), (8, 0), (9, 0),]
        );
        assert_eq!(trace.instructions, budget.min(31));
        assert_eq!(
            result,
            Err(if budget == 30 {
                Fault::Budget
            } else {
                Fault::InvalidRef
            })
        );
    }
}

#[test]
fn scalar_float_arena_preserves_payload_and_charges_each_word() {
    use Value::{Constant, F32Bits, F64Bits, Register as R};
    for (ty, value, words, output) in [
        (
            Type::F32,
            F32Bits(0xff80_0042),
            vec![0xff80_0042],
            Output::F32Bits(0xff80_0042),
        ),
        (
            Type::F64,
            F64Bits(0xfff0_0042_0099_0011),
            vec![0x0099_0011, 0xfff0_0042],
            Output::F64Bits(0xfff0_0042_0099_0011),
        ),
    ] {
        let p = Program {
            arguments: vec![Argument::TypedArena(2, ty.float_node_id().unwrap())],
            instructions: vec![
                Let(0, Node(0, Constant(1))),
                Let(1, NodeValue(0, R(0), None)),
                WriteNode { slot: 1, value },
                Let(2, NodeValue(0, R(0), None)),
                ReadNode { dst: 3, slot: 2 },
                Return(R(3)),
            ],
        }
        .verify_typed(PoolPolicy::FreeList, ty)
        .unwrap();
        let n = words.len();
        let first = 1 + n;
        let k = 5 + 3 * n;
        assert_eq!(p.longest_path() as usize, k);
        for budget in 0..=k + 1 {
            let mut trace = Trace::default();
            let outcome = run_typed(
                &p,
                &[Input::Arena(0)],
                &mut trace,
                NonZeroU32::MIN,
                budget as u32,
            )
            .unwrap();
            let writes = words
                .iter()
                .enumerate()
                .take(budget.saturating_sub(2 + n))
                .map(|(i, &word)| (first + i, word))
                .collect::<Vec<_>>();
            let reads = (first..first + n)
                .take(budget.saturating_sub(3 + 2 * n))
                .collect::<Vec<_>>();
            assert_eq!(trace.writes, writes);
            assert_eq!(trace.reads, reads);
            assert_eq!(trace.committed, budget >= k);
            if budget < k {
                assert_eq!(outcome.result, Err(Fault::Budget));
                assert_eq!(trace.aborted, Some(Fault::Budget));
            } else {
                assert_eq!(outcome.result.as_ref(), Ok(&output));
            }
        }
    }
}

#[test]
fn independent_offsets_and_budget_for_every_word_of_the_last_node() {
    let p = Program {
        arguments: vec![Argument::TypedArena(2, 0)],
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
            [6, 7][..budget.saturating_sub(2).min(2) as usize]
        );
        assert_eq!(
            trace.writes,
            [(6, 7), (7, 6)][..budget.saturating_sub(5).min(2) as usize]
        );
        assert_eq!(trace.instructions, budget.min(8));
        assert_eq!(trace.began, 1);
        if budget < 8 {
            assert_eq!(out.result, Err(Fault::Budget));
            assert_eq!(trace.aborted, Some(Fault::Budget));
            assert!(!trace.committed);
        } else {
            assert_eq!(out.result, Ok(Output::U32(6)));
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

// Last of two nodes base 3. Pool root 6 is number 2, generation 1.
// The u32 field follows a two-word integer, so its offset differs from its ordinal.
fn mixed(
    pool: bool,
    field: Option<u8>,
    first: Value,
) -> (stm_ir::VerifiedProgram, Input, usize, Trace) {
    use Value::Register as R;
    let (argument, input, base, root) = if pool {
        (
            Argument::TypedPool(2, 0),
            Input::Pool { base: 3, worker: 0 },
            15,
            6,
        )
    } else {
        (Argument::TypedArena(2, 0), Input::Arena(3), 12, 2)
    };
    let fields = vec![
        ("first".into(), first.literal_type().unwrap()),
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
                    (0, first),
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
        initial.push((14, 3));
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
        let (p, input, base, template) = mixed(pool, None, Value::Bool(false));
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
                reads.extend([(4, 14), (7, 14)]);
            }
            let resolve = if pool { 9 } else { 3 };
            reads.extend((0..8).map(|j| (resolve + j as u32 + 1, base + j)));
            if pool {
                // Resolve again, then recheck after all seven extractions.
                reads.extend([(26, 14), (37, 14)]);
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
fn every_requested_read_precedes_all_range_checks_and_reconstruction() {
    for pool in [false, true] {
        let last = if pool { 17 } else { 11 };
        for (first, offset, check, limit) in [
            (Value::Bool(false), 0, last + 1, 2),
            (Value::I8(-1), 0, last + 1, 256),
            (Value::U8(0), 0, last + 1, 256),
            (Value::U16(0), 0, last + 1, 65_536),
            (Value::I16(-1), 0, last + 1, 65_536),
            (Value::Bool(false), 4, last + 2, 2),
            (Value::I8(-1), 4, last + 2, 2),
        ] {
            let (p, input, base, template) = mixed(pool, None, first);
            for invalid in [limit, u32::MAX] {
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
            let (p, input, base, mut store) = mixed(pool, Some(field), Value::Bool(false));
            store.initial.insert(0, (base, 2));
            store.initial.insert(0, (base + 4, u32::MAX));
            let result = run_typed(&p, &[input], &mut store, NonZeroU32::MIN, u32::MAX).unwrap();
            assert_eq!(result.result, Ok(expected));
            let mut reads = if pool { vec![3, 14, 14] } else { vec![3] };
            reads.extend(base + offset..base + offset + width);
            assert_eq!(store.reads, reads);
            assert_eq!(store.instructions as usize, p.longest_path());
        }
    }
}

fn allocate_segmented(s: u32, l: u32, policy: PoolPolicy) -> stm_ir::VerifiedProgram {
    Program {
        arguments: vec![Argument::SegmentedPool(s, l, None)],
        instructions: vec![Let(0, Alloc(0)), Return(Value::Constant(1))],
    }
    .verify_for(policy)
    .unwrap()
}

#[test]
fn segmented_capacity_includes_all_heads_and_even_unused_bands() {
    use PoolPolicy::*;
    for (policy, capacity) in [
        (FreeList, 14 + 3 * 17 * 2),
        (WorkerFreeList(7), 20 + 3 * 17 * 2),
        (Indexed, 14 + 3 * 17 * 3),
        (Bitmap, 14 + 3 * 35),
        (HierarchicalBitmap, 14 + 3 * 36),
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
        (Bitmap, 48, 0, vec![4, 3, 48]),
        (Bitmap, 48, 1 << 17, vec![4, 3, 48]),
        (HierarchicalBitmap, 49, 2, vec![4, 3, 49]),
        (HierarchicalBitmap, 49, 0, vec![4, 3, 49]),
        (Indexed, 48, 18, vec![4, 3, 48]),
        (WorkerFreeList(3), 2, 20, vec![4, 3, 2]),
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
                (14, 0),
                (15, 3),
                (16, 0),
                (17, 0),
                (20, 0),
                (21, 0),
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
            0 => vec![4, 3, 2, 16, 17],
            1 => vec![4, 3, 14, 15, 20, 21],
            _ => vec![4, 3, 15, 20, 21],
        };
        assert_eq!(store.reads, expected);
    }
}

#[test]
fn fixed_wide_array_charges_each_word_and_checks_the_whole_index_before_io() {
    let p = Program {
        arguments: vec![
            Argument::Array(2, Type::I64),
            Argument::Scalar,
            Argument::Var(Type::I64),
        ],
        instructions: vec![
            Let(0, Resolve(0, Value::Scalar(1))),
            ReadNode { dst: 1, slot: 0 },
            Let(2, Resolve(2, Value::Constant(0))),
            WriteNode {
                slot: 2,
                value: Value::Register(1),
            },
            Return(Value::Register(1)),
        ],
    }
    .verify_typed(PoolPolicy::FreeList, Type::I64)
    .unwrap();
    let run = |base, i, budget| {
        let mut trace = Trace {
            initial: vec![(5, 7), (6, 0x8000_0000)],
            ..Trace::default()
        };
        let inputs = [Input::Array(base), Input::Scalar(i), Input::Slot(9)];
        let out = run_typed(&p, &inputs, &mut trace, NonZeroU32::MIN, budget).unwrap();
        (trace, out.result)
    };
    assert_eq!(p.longest_path(), 10);
    for budget in 0..=11 {
        let (trace, result) = run(3, 1, budget);
        assert_eq!(
            trace.reads,
            [5, 6][..budget.saturating_sub(1).min(2) as usize]
        );
        assert_eq!(
            trace.writes,
            [(9, 7), (10, 0x8000_0000)][..budget.saturating_sub(7).min(2) as usize]
        );
        assert_eq!(trace.instructions, budget.min(10));
        assert_eq!(trace.committed, budget >= 10);
        if budget < 10 {
            assert_eq!(trace.aborted, Some(Fault::Budget));
            assert_eq!(result, Err(Fault::Budget));
        } else {
            assert_eq!(result, Ok(Output::I64(i64::MIN + 7)));
        }
    }
    for (base, i) in [(3, 2), (3, u32::MAX), (usize::MAX - 2, 1)] {
        let (trace, result) = run(base, i, 10);
        assert_eq!(result, Err(Fault::OutOfBounds));
        assert!(trace.reads.is_empty() && trace.writes.is_empty());
        assert_eq!(trace.aborted, Some(Fault::OutOfBounds));
    }
}

#[test]
fn overlapping_fixed_handles_require_the_same_nominal_type_and_element_boundaries() {
    let record = |name: &str| StructDef {
        name: name.into(),
        fields: vec![("value".into(), Type::U64)],
    };
    let p = Program {
        arguments: vec![
            Argument::Array(2, Type::Struct(0)),
            Argument::Array(2, Type::Struct(0)),
            Argument::Var(Type::Struct(0)),
            Argument::Var(Type::Struct(1)),
            Argument::Var(Type::U32),
        ],
        instructions: vec![Return(Value::Constant(1))],
    }
    .verify_values(
        PoolPolicy::FreeList,
        Type::U32,
        Values {
            definitions: vec![record("Left"), record("Right")].into(),
            ..Values::default()
        },
    )
    .unwrap();
    // The first array starts at an odd word, so its elements begin at 1 and 3.
    // A second array starting at 3 can share that complete second element.
    let valid = [
        Input::Array(1),
        Input::Array(3),
        Input::Slot(3),
        Input::Slot(7),
        Input::Slot(9),
    ];
    let mut trace = Trace::default();
    for (index, invalid) in [
        (0, Input::Slot(1)),
        (1, Input::Array(2)),
        (2, Input::Array(3)),
        (2, Input::Slot(4)),
        (3, Input::Slot(3)),
        (4, Input::Slot(6)),
    ] {
        let mut inputs = valid.clone();
        inputs[index] = invalid;
        let result = run_typed(&p, &inputs, &mut trace, NonZeroU32::MIN, 1);
        assert_eq!(result.unwrap_err(), InputError::Type(index));
        assert_eq!(trace.began, 0);
    }
    let result = run_typed(&p, &valid, &mut trace, NonZeroU32::MIN, 1).unwrap();
    assert_eq!(result.result, Ok(Output::U32(1)));
    assert_eq!(trace.began, 1);
}

#[test]
fn segmented_header_bound_checks_all_words_of_the_fixed_prefix() {
    let p = Program {
        arguments: vec![
            Argument::Array(2, Type::I64),
            Argument::Var(Type::U64),
            Argument::SegmentedPool(2, 1, None),
        ],
        instructions: vec![Return(Value::Constant(1))],
    }
    .verify_for(PoolPolicy::FreeList)
    .unwrap();
    let mut trace = Trace::default();
    let mut run = |array, var| {
        let inputs = [
            Input::Array(array),
            Input::Slot(var),
            Input::SegmentedPool { base: 6, owner: 1 },
        ];
        stm_reference::run_segmented(&p, &inputs, &mut trace, NonZeroU32::MIN, 1)
    };
    assert_eq!(run(3, 0), Err(InputError::Type(0)));
    assert_eq!(run(0, 5), Err(InputError::Type(1)));
    assert_eq!(run(0, 4).unwrap().result, Ok(Output::U32(1)));
    assert_eq!(trace.began, 1);
}

#[test]
fn fixed_aliases_cannot_reach_any_arena_or_pool_word() {
    use Argument::{Arena, Array, Pool, TypedArena, TypedPool, Var};
    use PoolPolicy::{Bitmap, FreeList, HierarchicalBitmap, WorkerFreeList};
    // Each Link has a two-word value and a one-word reference.
    let values = Values {
        definitions: vec![StructDef {
            name: "Link".into(),
            fields: vec![
                ("data".into(), Type::I64),
                ("next".into(), Type::NodeRef(0)),
            ],
        }]
        .into(),
        ..Values::default()
    };
    // Explicit sizes cover roots, every generation and link, and the last
    // word of each management layout, including the third bitmap band.
    for (reservation, policy, size) in [
        (Arena(3), FreeList, 1 + 3),
        (TypedArena(2, 0), FreeList, 1 + 2 * 3),
        (Pool(2), FreeList, 2 + 2 * 2 + 1),
        (TypedPool(2, 0), FreeList, 2 + 2 * 4 + 1),
        (TypedPool(4, 0), WorkerFreeList(4), 2 + 4 * 4 + 4),
        (Pool(33), Bitmap, 2 + 33 * 2 + 2),
        (
            TypedPool(1025, 0),
            HierarchicalBitmap,
            2 + 1025 * 4 + 33 + 2 + 1,
        ),
    ] {
        for reverse in [false, true] {
            for (fixed, width) in [(Var(Type::U32), 1), (Array(2, Type::U64), 4)] {
                let mut arguments = vec![reservation, fixed];
                if reverse {
                    arguments.reverse();
                }
                let p = Program {
                    arguments,
                    instructions: vec![Return(Value::Constant(1))],
                }
                .verify_values(policy, Type::U32, values.clone())
                .unwrap();
                let check = |base, offset, valid| {
                    let node = if reservation.is_pool() {
                        Input::Pool { base, worker: 7 }
                    } else {
                        Input::Arena(base)
                    };
                    let value = if width == 1 {
                        Input::Slot(offset)
                    } else {
                        Input::Array(offset)
                    };
                    let mut inputs = [node, value];
                    if reverse {
                        inputs.reverse();
                    }
                    let mut trace = Trace::default();
                    let result = run_typed(&p, &inputs, &mut trace, NonZeroU32::MIN, 1);
                    if valid {
                        assert_eq!(result.unwrap().result, Ok(Output::U32(1)));
                        assert_eq!(trace.began, 1);
                    } else {
                        assert_eq!(
                            result,
                            Err(InputError::Type(1)),
                            "{reservation:?} {inputs:?}"
                        );
                        assert_eq!(trace.began, 0);
                    }
                };
                let base = 12;
                check(base, base - width, true);
                check(base, base + size, true);
                check(base, base - width + 1, false);
                for offset in base..base + size {
                    check(base, offset, false);
                }
                // Never wrap the exclusive end of either interval.
                check(usize::MAX - size + 1, usize::MAX, false);
                check(usize::MAX, usize::MAX - width + 1, false);
            }
        }
    }
}

#[test]
fn repeated_reservation_arguments_must_describe_the_same_region() {
    use Argument::{Arena, Pool};
    let pool = |base, worker| Input::Pool { base, worker };
    for (a, b, first, second, valid) in [
        (Arena(3), Arena(3), Input::Arena(1), Input::Arena(1), true),
        (Pool(3), Pool(3), pool(1, 0), pool(1, 2), true),
        (Arena(3), Arena(3), Input::Arena(1), Input::Arena(5), false),
        (Pool(3), Pool(3), pool(1, 0), pool(20, 0), false),
        (Arena(3), Arena(4), Input::Arena(1), Input::Arena(1), false),
        (Pool(3), Pool(4), pool(1, 0), pool(1, 0), false),
        (Arena(3), Pool(3), Input::Arena(1), pool(1, 0), false),
        (Pool(3), Arena(3), pool(1, 0), Input::Arena(20), false),
    ] {
        let p = Program {
            arguments: vec![a, b],
            instructions: vec![Return(Value::Constant(1))],
        }
        .verify_for(PoolPolicy::WorkerFreeList(3))
        .unwrap();
        let mut trace = Trace::default();
        let result = run_typed(&p, &[first, second], &mut trace, NonZeroU32::MIN, 1);
        if valid {
            assert_eq!(result.unwrap().result, Ok(Output::U32(1)));
            assert_eq!(trace.began, 1);
        } else {
            assert_eq!(result, Err(InputError::Type(1)));
            assert_eq!(trace.began, 0);
        }
    }
}
