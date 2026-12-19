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
