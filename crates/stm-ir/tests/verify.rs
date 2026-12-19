use stm_ir::{
    Argument::{Cell, Scalar as ScalarArg},
    Error,
    Expression::*,
    Instruction::{self, *},
    Program, Type,
    Value::*,
};

const ZERO: stm_ir::Value = Constant(0);
const FLAG: Instruction = Let(0, Less(ZERO, Constant(1)));
fn branch(end: usize) -> Instruction {
    If {
        condition: Register(0),
        end,
    }
}

fn reject(instructions: Vec<Instruction>, expected: Error) {
    let program = Program {
        arguments: vec![Cell, ScalarArg],
        instructions,
    };
    assert_eq!(program.verify().unwrap_err().reason, expected);
}

#[test]
fn invalid_operands_are_rejected_before_indexing_or_shifting() {
    for op in [
        Let(0, Read(usize::MAX)),
        Let(0, SameSlot(0, 1)),
        Write(1, ZERO),
        Write(usize::MAX, ZERO),
        Return(Scalar(0)),
        Abort(Scalar(2)),
    ] {
        reject(vec![op, Retry], Error::InvalidArgument);
    }
    for op in [
        Let(1, Copy(ZERO)),
        Return(Register(usize::MAX)),
        Let(0, Copy(Register(0))),
    ] {
        reject(vec![op, Retry], Error::InvalidRegister);
    }
    reject(vec![FLAG, FLAG, Retry], Error::InvalidRegister);
    for op in [
        Return(Register(0)),
        Write(0, Register(0)),
        Abort(Register(0)),
        Let(1, CheckedSub(Register(0), ZERO)),
        If {
            condition: ZERO,
            end: 3,
        },
    ] {
        reject(vec![FLAG, op, Retry, Retry], Error::TypeMismatch);
    }
}

#[test]
fn branches_are_nested_reachable_and_terminated() {
    reject(vec![], Error::MissingExit);
    reject(
        vec![FLAG, branch(3), Retry, Write(0, ZERO)],
        Error::MissingExit,
    );
    reject(
        vec![FLAG, branch(4), Retry, Retry, Retry],
        Error::Unreachable,
    );
    for end in [0, 1, 2, 4, usize::MAX] {
        reject(vec![FLAG, branch(end), Retry, Retry], Error::InvalidBranch);
    }
    reject(
        vec![FLAG, branch(4), branch(5), Retry, Retry, Retry],
        Error::InvalidBranch,
    );
    reject(
        vec![FLAG, branch(3), Let(1, Read(0)), Return(Register(1))],
        Error::Uninitialized,
    );
}

#[test]
fn joins_keep_only_definite_registers_and_longest_incoming_path() {
    let p = Program {
        arguments: vec![Cell, ScalarArg, Cell],
        instructions: vec![
            FLAG,
            branch(5),
            branch(5),
            Write(2, ZERO),
            Write(2, Scalar(1)),
            branch(9),
            Let(1, Read(2)),
            Write(0, Register(1)),
            Abort(ZERO),
            Let(2, Read(0)),
            Return(Register(2)),
        ],
    }
    .verify()
    .unwrap();
    assert_eq!(p.longest_path(), 9);
    assert_eq!(p.registers(), &[Type::Bool, Type::U32, Type::U32]);
    assert_eq!((p.effects().reads, p.effects().writes), (5, 5));
    assert!(p.effects().may_abort);
    assert!(!p.effects().may_block);
}

#[test]
fn verifier_checks_each_limit_independently() {
    for (kind, max, reason) in [
        (Cell, 32, Error::TooManyCells),
        (ScalarArg, 16, Error::TooManyScalars),
    ] {
        let program = |n| Program {
            arguments: vec![kind; n],
            instructions: vec![Retry],
        };
        program(max).verify().unwrap();
        assert_eq!(program(max + 1).verify().unwrap_err().reason, reason);
    }
    let registers = |n| Program {
        arguments: vec![],
        instructions: (0..n)
            .map(|i| Let(i, Copy(ZERO)))
            .chain([Return(Register(n - 1))])
            .collect(),
    };
    assert_eq!(registers(64).verify().unwrap().registers().len(), 64);
    assert_eq!(
        registers(65).verify().unwrap_err().reason,
        Error::TooManyRegisters
    );
    let writes = |n| Program {
        arguments: vec![Cell],
        instructions: std::iter::repeat_n(Write(0, ZERO), n)
            .chain([Retry])
            .collect(),
    };
    assert_eq!(writes(255).verify().unwrap().longest_path(), 256);
    assert_eq!(
        writes(256).verify().unwrap_err().reason,
        Error::TooManyInstructions
    );
}

#[test]
fn g01_inline_results_require_a_scoped_initialized_return() {
    let frame = |end| Inline { dst: 0, end };
    reject(vec![Check(ZERO), Retry], Error::TypeMismatch);
    reject(
        vec![frame(2), Return(Register(0)), Retry],
        Error::Uninitialized,
    );
    reject(
        vec![
            frame(3),
            Let(1, Read(0)),
            Return(Register(1)),
            Return(Register(1)),
        ],
        Error::Uninitialized,
    );
    reject(vec![frame(2), Write(0, ZERO), Retry], Error::MissingExit);
    reject(
        vec![frame(2), Retry, Return(Register(0))],
        Error::Unreachable,
    );
    reject(vec![frame(2), Return(ZERO)], Error::InvalidBranch);
    reject(
        vec![frame(3), Inline { dst: 1, end: 3 }, Return(ZERO), Retry],
        Error::InvalidBranch,
    );
    reject(
        vec![
            FLAG,
            Inline { dst: 1, end: 4 },
            branch(4),
            Return(ZERO),
            Retry,
        ],
        Error::InvalidBranch,
    );
    reject(
        vec![
            FLAG,
            branch(4),
            Inline { dst: 1, end: 4 },
            Return(ZERO),
            Return(Register(1)),
        ],
        Error::Uninitialized,
    );
}

#[test]
fn g01_forged_operator_operands() {
    for op in [
        CheckedMul, CheckedDiv, CheckedRem, CheckedShl, CheckedShr, BitAnd, BitOr, BitXor,
    ] {
        for expr in [op(Register(0), ZERO), op(ZERO, Register(0))] {
            reject(vec![FLAG, Let(1, expr), Retry], Error::TypeMismatch);
        }
        reject(
            vec![Let(0, op(Scalar(0), ZERO)), Retry],
            Error::InvalidArgument,
        );
    }
    reject(
        vec![Let(0, Not(Register(usize::MAX))), Retry],
        Error::InvalidRegister,
    );
    reject(
        vec![FLAG, Let(1, Not(Register(0))), Return(Register(1))],
        Error::TypeMismatch,
    );
    reject(
        vec![
            FLAG,
            branch(3),
            Let(1, Read(0)),
            Let(2, Not(Register(1))),
            Retry,
        ],
        Error::Uninitialized,
    );
}

#[test]
fn g01_slots_require_array_provenance_and_cannot_escape() {
    use stm_ir::{Argument::Array, Location};
    let verify = |instructions| {
        Program {
            arguments: vec![Array(3), Cell],
            instructions,
        }
        .verify()
    };
    let slot = Let(0, Resolve(0, ZERO));
    let r = Register(0);
    for op in [
        Return(r),
        Abort(r),
        Write(1, r),
        WriteAt(0, r),
        Check(r),
        Let(1, Resolve(0, r)),
        Let(1, Copy(r)),
        Let(1, Not(r)),
        Let(1, CheckedAdd(r, ZERO)),
    ] {
        assert_eq!(
            verify(vec![slot, op, Retry]).unwrap_err().reason,
            Error::TypeMismatch
        );
    }
    for op in [
        Let(1, ReadAt(0)),
        WriteAt(0, ZERO),
        Let(1, SameAt(Location::Slot(0), Location::Cell(1))),
    ] {
        assert_eq!(
            verify(vec![Let(0, Copy(ZERO)), op, Retry])
                .unwrap_err()
                .reason,
            Error::TypeMismatch
        );
    }
    for op in [
        Let(0, Resolve(1, ZERO)),
        Let(0, Resolve(usize::MAX, ZERO)),
        Let(0, Read(0)),
        Let(0, SameAt(Location::Cell(0), Location::Cell(1))),
        Write(0, ZERO),
    ] {
        assert_eq!(
            verify(vec![op, Retry]).unwrap_err().reason,
            Error::InvalidArgument
        );
    }
    assert_eq!(
        verify(vec![
            FLAG,
            branch(3),
            Let(1, Resolve(0, ZERO)),
            WriteAt(1, ZERO),
            Retry
        ])
        .unwrap_err()
        .reason,
        Error::Uninitialized
    );
    assert_eq!(
        verify(vec![Let(0, ReadAt(usize::MAX)), Retry])
            .unwrap_err()
            .reason,
        Error::InvalidRegister
    );
    assert_eq!(
        Program {
            arguments: vec![Array(0)],
            instructions: vec![Retry]
        }
        .verify()
        .unwrap_err()
        .reason,
        Error::InvalidArgument
    );
}

#[test]
fn g01_arena_slots_and_references_cannot_be_forged_or_converted() {
    use stm_ir::{Argument::Arena, Location};
    for shape in [Arena(0, 1), Arena(1, 0), Arena(1, 3), Arena(1, u32::MAX)] {
        assert_eq!(
            Program {
                arguments: vec![shape],
                instructions: vec![Retry]
            }
            .verify()
            .unwrap_err()
            .reason,
            Error::InvalidArgument
        );
    }
    let verify = |instructions| {
        Program {
            arguments: vec![Arena(2, 1), Arena(2, 1), Cell],
            instructions,
        }
        .verify()
    };
    let r = Register(0);
    let prefix = [
        Let(0, Null(0)),
        Let(1, Root(1)),
        Let(2, ReadAt(1)),
        Let(3, Field(0, r, None)),
    ];
    for op in [
        Return(r),
        Abort(r),
        Check(r),
        Write(2, r),
        WriteAt(1, ZERO),
        WriteAt(1, r),
        WriteAt(3, r),
        Let(4, Copy(Register(1))),
        Let(4, Not(r)),
        Let(4, SameRef(r, Register(2))),
        Let(4, IsNull(ZERO)),
        Let(4, Equal(r, r)),
        Let(4, CheckedAdd(r, ZERO)),
        Let(4, Node(0, r)),
        Let(4, Field(0, ZERO, None)),
        Let(4, Field(1, r, Some(0))),
        Let(4, ReadAt(0)),
        Let(4, SameAt(Location::Slot(1), Location::Slot(3))),
    ] {
        let mut code = prefix.to_vec();
        code.extend([op, Retry]);
        assert_eq!(
            verify(code).unwrap_err().reason,
            Error::TypeMismatch,
            "{op:?}"
        );
    }
    for expr in [
        Root(2),
        Null(2),
        Node(usize::MAX, ZERO),
        Field(0, r, Some(1)),
        Field(1, Register(2), Some(u32::MAX)),
        Resolve(0, ZERO),
    ] {
        let mut code = prefix.to_vec();
        code.extend([Let(4, expr), Retry]);
        assert_eq!(verify(code).unwrap_err().reason, Error::InvalidArgument);
    }
    let p = verify(
        prefix
            .into_iter()
            .chain([
                Let(4, Copy(Register(2))),
                WriteAt(1, Register(4)),
                Return(ZERO),
            ])
            .collect(),
    )
    .unwrap();
    assert_eq!(
        p.registers(),
        &[
            Type::Ref(0),
            Type::RefSlot(1),
            Type::Ref(1),
            Type::Slot(0),
            Type::Ref(1)
        ]
    );
}

#[test]
fn g01_pool_provenance_and_private_slots() {
    use stm_ir::{
        Argument::{Arena, Pool},
        Location,
    };
    for invalid in [Pool(0, 1), Pool(0x8000_0000, 1), Pool(2, 0), Pool(2, 3)] {
        let p = Program {
            arguments: vec![invalid],
            instructions: vec![Retry],
        };
        assert_eq!(p.verify().unwrap_err().reason, Error::InvalidArgument);
    }
    let verify = |instructions| {
        Program {
            arguments: vec![Pool(2, 1), Pool(2, 1), Arena(2, 1), Cell],
            instructions,
        }
        .verify()
    };
    let r = Register(0);
    let prefix = [
        Let(0, Alloc(0)),
        Let(1, Tail(1)),
        Let(2, Field(0, r, None)),
        Let(3, Root(0)),
    ];
    for op in [
        Let(4, Node(0, ZERO)),
        Let(4, Alloc(2)),
        Let(4, Alloc(usize::MAX)),
        Let(4, Tail(2)),
        Let(4, Field(0, r, Some(1))),
        Let(4, Read(0)),
        Let(4, Resolve(0, ZERO)),
        Let(4, SameAt(Location::Cell(0), Location::Cell(3))),
        Write(1, ZERO),
        Free(2, r),
    ] {
        let code = prefix.into_iter().chain([op, Retry]).collect();
        assert_eq!(
            verify(code).unwrap_err().reason,
            Error::InvalidArgument,
            "{op:?}"
        );
    }
    for op in [
        WriteAt(1, r),
        WriteAt(2, r),
        WriteAt(3, ZERO),
        Write(3, r),
        Let(4, Field(1, r, None)),
        Let(4, Field(0, ZERO, Some(0))),
        Free(0, ZERO),
        Free(1, r),
        Free(0, Register(3)),
        Return(r),
        Abort(r),
    ] {
        let code = prefix.into_iter().chain([op, Retry]).collect();
        assert_eq!(
            verify(code).unwrap_err().reason,
            Error::TypeMismatch,
            "{op:?}"
        );
    }
    // An old slot cannot be read after its node became free. A write
    // to it must instead include a fresh live-state check after the RHS.
    let code = prefix
        .into_iter()
        .chain([Free(0, r), Let(4, ReadAt(2)), Retry])
        .collect();
    assert_eq!(verify(code).unwrap_err().reason, Error::InvalidRegister);
    let code = prefix
        .into_iter()
        .chain([Free(0, r), WriteAt(2, ZERO), Retry])
        .collect();
    let p = verify(code).unwrap();
    use stm_ir::PoolStep::*;
    assert_eq!(
        p.pool_operation(5).unwrap().steps,
        [
            Decode {
                reference: r,
                nullable: false
            },
            ReadLiveState,
            RequireLive,
            WriteField
        ]
    );
}

#[test]
fn free_list_expansion_is_closed_ordered_and_costed() {
    use stm_ir::{Argument::Pool, PoolStep::*};
    let p = Program {
        arguments: vec![Pool(8, 2)],
        instructions: vec![Let(0, Alloc(0)), Free(0, Register(0)), Return(ZERO)],
    }
    .verify()
    .unwrap();
    assert_eq!(
        p.pool_operation(0).unwrap().steps,
        [
            ReadHead,
            RequireCandidate,
            ReadState,
            RequireFree,
            ReadNext,
            CheckNext,
            PopHead,
            AdvanceGeneration,
            MarkUsed,
            Clear(0),
            Clear(1),
            Clear(2)
        ]
    );
    assert_eq!(
        p.pool_operation(1).unwrap().steps,
        [
            Decode {
                reference: Register(0),
                nullable: false
            },
            ReadLiveState,
            RequireLive,
            MarkFree,
            ReadHead,
            CheckHead,
            PushLink,
            PushHead
        ]
    );
    assert_eq!(
        (p.expanded_len(), p.longest_path(), p.registers().len()),
        (21, 21, 6)
    );
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (5, 8)
    );
    assert!(p.effects().may_block);
    // The private management temporaries cannot be used as DSL values.
    let p = Program {
        arguments: vec![Pool(8, 2)],
        instructions: vec![Let(0, Alloc(0)), Return(Register(1))],
    };
    assert_eq!(p.verify().unwrap_err().reason, Error::InvalidRegister);
}

#[test]
fn streaming_expansion_counter_is_bounded_on_unverified_input() {
    use stm_ir::{Argument::Pool, ExpansionLimits, PoolPolicy};
    let mut counter = ExpansionLimits::default();
    let mut charge = |args: &[stm_ir::Argument], op| counter.charge(args, PoolPolicy::FreeList, op);
    assert_eq!(
        charge(&[], Let(usize::MAX, Alloc(0))),
        Err(Error::InvalidRegister)
    );
    assert_eq!(
        charge(&[], Let(0, Alloc(usize::MAX))),
        Err(Error::InvalidArgument)
    );
    assert_eq!(
        charge(&[Pool(1, u32::MAX)], Let(0, Alloc(0))),
        Err(Error::InvalidArgument)
    );
    // The counter never follows an unchecked index. Operand provenance
    // and other semantic errors are the final verifier's responsibility.
    charge(&[], Let(0, ReadAt(usize::MAX))).unwrap();
    charge(&[], WriteAt(usize::MAX, ZERO)).unwrap();
}

#[test]
fn bitmap_steps_are_bounded_and_cannot_be_forged() {
    use stm_ir::{Argument::Pool, Level, PoolPolicy::*, PoolStep::*};
    for policy in [Bitmap, HierarchicalBitmap] {
        for op in [
            Let(0, Read(0)),
            Write(0, ZERO),
            Let(0, Resolve(0, ZERO)),
            Let(0, Node(0, ZERO)),
            Let(0, Alloc(usize::MAX)),
            Free(usize::MAX, ZERO),
        ] {
            let e = Program {
                arguments: vec![Pool(1025, 1)],
                instructions: vec![op, Retry],
            }
            .verify_for(policy)
            .unwrap_err();
            assert_eq!(e.reason, Error::InvalidArgument);
        }
        // Neither a management word nor an internal bit index is a public register.
        let p = Program {
            arguments: vec![Pool(1025, 1)],
            instructions: vec![Let(0, Alloc(0)), Return(Register(1))],
        };
        assert_eq!(
            p.verify_for(policy).unwrap_err().reason,
            Error::InvalidRegister
        );
    }
    let program = |n| Program {
        arguments: vec![Pool(n, 1)],
        instructions: vec![Let(0, Alloc(0)), Free(0, Register(0)), Return(ZERO)],
    };
    let leaf = Level {
        depth: 0,
        offset: 0,
        bits: 1025,
    };
    let middle = Level {
        depth: 1,
        offset: 33,
        bits: 33,
    };
    let top = Level {
        depth: 2,
        offset: 35,
        bits: 2,
    };
    let h = program(1025).verify_for(HierarchicalBitmap).unwrap();
    assert_eq!(HierarchicalBitmap.management_cells(1025), 36);
    assert_eq!(
        &h.pool_operation(0).unwrap().steps[..16],
        &[
            ReadWord(top),
            CheckWord(top),
            PickBit(top),
            ReadWord(middle),
            CheckWord(middle),
            PickBit(middle),
            ReadWord(leaf),
            CheckWord(leaf),
            PickBit(leaf),
            ReadState,
            RequireFree,
            UpdateWord(leaf),
            Propagate(leaf),
            UpdateWord(middle),
            Propagate(middle),
            UpdateWord(top),
        ]
    );
    assert_eq!(
        &h.pool_operation(1).unwrap().steps[4..],
        &[
            ReadWord(leaf),
            CheckWord(leaf),
            UpdateWord(leaf),
            Propagate(leaf),
            ReadWord(middle),
            CheckWord(middle),
            UpdateWord(middle),
            Propagate(middle),
            ReadWord(top),
            CheckWord(top),
            UpdateWord(top)
        ]
    );
    assert_eq!(
        (h.expanded_len(), h.longest_path(), h.registers().len()),
        (36, 36, 12)
    );
    assert_eq!(
        (h.effects().read_bound(), h.effects().write_bound()),
        (8, 10)
    );
    let b = program(1025).verify_for(Bitmap).unwrap();
    assert_eq!(Bitmap.management_cells(1025), 33);
    let scan = &b.pool_operation(0).unwrap().steps;
    for i in 0..33 {
        assert_eq!(
            &scan[i * 2..i * 2 + 2],
            &[ScanRead(i as u32), ScanCheck(i as u32)]
        );
    }
    assert_eq!(
        &scan[66..70],
        &[PickBit(leaf), ReadState, RequireFree, UpdateWord(leaf)]
    );
    assert_eq!(
        (b.expanded_len(), b.longest_path(), b.registers().len()),
        (82, 82, 40)
    );
    assert_eq!(
        (b.effects().read_bound(), b.effects().write_bound()),
        (36, 6)
    );
    assert_ne!(b.program_hash(), h.program_hash());
    let huge = program(0x7fff_ffff);
    assert_eq!(
        huge.verify_for(Bitmap).unwrap_err().reason,
        Error::TooManyInstructions
    );
    let h = program(0x7fff_ffff).verify_for(HierarchicalBitmap).unwrap();
    assert_eq!(
        h.pool_operation(0)
            .unwrap()
            .steps
            .iter()
            .filter(|s| matches!(s, PickBit(_)))
            .count(),
        7
    );
}

#[test]
fn g01_worker_lists_validate_every_shape_and_bill_the_scan_join() {
    use stm_ir::{Argument::Pool, ExpansionLimits, PoolPolicy::WorkerFreeList, PoolStep::*};

    let build = |len, s| {
        Program {
            arguments: vec![Pool(len, 1)],
            instructions: vec![Let(0, Alloc(0)), Return(ZERO)],
        }
        .verify_for(WorkerFreeList(s))
    };
    for s in [0, 0x8000_0000, u32::MAX] {
        let e = Program {
            arguments: vec![],
            instructions: vec![Return(ZERO)],
        }
        .verify_for(WorkerFreeList(s))
        .unwrap_err();
        assert_eq!((e.pc, e.reason), (None, Error::InvalidArgument));
    }
    for s in [0, 8, u32::MAX] {
        let policy = WorkerFreeList(s);
        let args = [Pool(7, 1)];
        for op in [Let(0, Alloc(0)), Free(0, ZERO)] {
            assert_eq!(
                ExpansionLimits::default().charge(&args, policy, op),
                Err(Error::InvalidArgument)
            );
        }
        let e = Program {
            arguments: vec![Pool(10, 1), Pool(7, 1)],
            instructions: vec![Return(ZERO)],
        }
        .verify_for(policy)
        .unwrap_err();
        assert_eq!((e.pc, e.reason), (None, Error::InvalidArgument));
    }
    for bad in [
        Let(0, Read(0)),
        Write(0, ZERO),
        Let(0, Resolve(0, ZERO)),
        Let(0, Alloc(usize::MAX)),
    ] {
        let e = Program {
            arguments: vec![Pool(7, 1)],
            instructions: vec![bad, Retry],
        }
        .verify_for(WorkerFreeList(3))
        .unwrap_err();
        assert_eq!(e.reason, Error::InvalidArgument);
    }
    let e = Program {
        arguments: vec![Pool(7, 1)],
        instructions: vec![Let(0, Alloc(0)), Return(Register(1))],
    }
    .verify_for(WorkerFreeList(3))
    .unwrap_err();
    assert_eq!(e.reason, Error::InvalidRegister);
    let program = build(7, 3).unwrap();
    assert_eq!(program.pool_policy().management_cells(7), 3);
    assert_eq!(
        program.pool_operation(0).unwrap().steps,
        [
            ListRead(0),
            ListCheck(0),
            ListRead(1),
            ListCheck(1),
            ListRead(2),
            ListCheck(2),
            ReadState,
            RequireFree,
            ReadNext,
            CheckNext,
            PopHead,
            AdvanceGeneration,
            MarkUsed,
            Clear(0),
            Clear(1)
        ]
    );
    assert_eq!(
        (
            program.expanded_len(),
            program.longest_path(),
            program.registers().len()
        ),
        (16, 16, 7)
    );
    assert_eq!(
        (
            program.effects().read_bound(),
            program.effects().write_bound()
        ),
        (5, 4)
    );
    assert_eq!(build(60, 60).unwrap().registers().len(), 64);
    for (s, reason) in [
        (61, Error::TooManyRegisters),
        (0x7fff_ffff, Error::TooManyInstructions),
    ] {
        let e = build(0x7fff_ffff, s).unwrap_err();
        assert_eq!((e.pc, e.reason), (Some(0), reason));
    }
    // The policy and split count must distinguish even programs without a scan.
    let hash = |policy| {
        Program {
            arguments: vec![Pool(0x7fff_ffff, 1)],
            instructions: vec![Return(ZERO)],
        }
        .verify_for(policy)
        .unwrap()
        .program_hash()
    };
    assert_ne!(hash(WorkerFreeList(1)), hash(stm_ir::PoolPolicy::FreeList));
    assert_ne!(hash(WorkerFreeList(3)), hash(WorkerFreeList(0x7fff_ff03)));
}

#[test]
fn typed_returns_and_aborts_are_checked_independently() {
    use stm_ir::{Argument, PoolPolicy};
    let check = |ops, result| {
        Program {
            arguments: vec![Argument::Typed(Type::Bool)],
            instructions: ops,
        }
        .verify_typed(PoolPolicy::FreeList, result)
    };
    check(vec![Return(Scalar(0))], Type::Bool).unwrap();
    for ops in [
        vec![Return(ZERO)],
        vec![Abort(Bool(true))],
        vec![Let(0, Equal(Bool(true), ZERO)), Return(Register(0))],
        vec![
            TypedInline {
                dst: 0,
                end: 2,
                result: Type::Bool,
            },
            Return(ZERO),
            Return(Register(0)),
        ],
        vec![
            TypedInline {
                dst: 0,
                end: 2,
                result: Type::Ref(0),
            },
            Return(Bool(false)),
            Return(Register(0)),
        ],
    ] {
        assert_eq!(
            check(ops, Type::Bool).unwrap_err().reason,
            Error::TypeMismatch
        );
    }
    assert_eq!(
        check(vec![Retry], Type::Slot(0)).unwrap_err().reason,
        Error::TypeMismatch
    );
}
