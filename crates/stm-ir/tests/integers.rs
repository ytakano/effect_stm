use stm_ir::{
    Argument, Error,
    Expression::*,
    Instruction::{self, *},
    PoolPolicy, Program, Type,
    Value::*,
    Values, VerifiedProgram,
};

fn verify(steps: Vec<Instruction>, ty: Type) -> Result<VerifiedProgram, stm_ir::VerificationError> {
    Program {
        arguments: vec![
            Argument::Var(Type::U32),
            Argument::Array(1, Type::U32),
            Argument::Arena(1),
        ],
        instructions: steps,
    }
    .verify_typed(PoolPolicy::FreeList, ty)
}

fn reject(steps: Vec<Instruction>, at: usize) {
    let e = verify(steps, Type::U32).unwrap_err();
    assert_eq!((e.pc, e.reason), (Some(at), Error::TypeMismatch));
}

#[test]
fn g01_verify_width_sign_and_shift_domain_independently() {
    let ints = [
        (Type::U8, U8(1)),
        (Type::I8, I8(1)),
        (Type::U16, U16(1)),
        (Type::I16, I16(1)),
        (Type::U32, Constant(1)),
        (Type::I32, I32(1)),
        (Type::U64, U64(1)),
        (Type::I64, I64(1)),
    ];
    for (ty, a) in ints {
        assert_eq!(Values::default().width(ty), Some(1));
        for (other, b) in ints {
            let p = verify(
                vec![Let(0, CheckedCast(other, a)), Return(Register(0))],
                other,
            )
            .unwrap();
            assert_eq!(p.registers(), &[other]);
            for op in [
                CheckedAdd(a, b),
                CheckedSub(a, b),
                CheckedMul(a, b),
                CheckedDiv(a, b),
                CheckedRem(a, b),
                BitAnd(a, b),
                BitOr(a, b),
                BitXor(a, b),
                Equal(a, b),
                Less(a, b),
                CheckedShl(a, b),
                CheckedShr(a, b),
            ] {
                let wanted = match op {
                    CheckedShl(..) | CheckedShr(..) => Type::U32,
                    _ => ty,
                };
                let result = if matches!(op, Equal(..) | Less(..)) {
                    Type::Bool
                } else {
                    ty
                };
                let steps = vec![Let(0, op), Return(Register(0))];
                if other == wanted {
                    let p = verify(steps, result).unwrap();
                    assert_eq!(p.registers(), &[result]);
                    assert_eq!(p.longest_path(), 2);
                } else {
                    reject(steps, 0);
                }
            }
        }
    }
}

#[test]
fn g01_integer_operations_cannot_expose_internal_values_or_bypass_u32_locations() {
    for bad in [
        CheckedNeg(U8(0)),
        CheckedNeg(U16(0)),
        CheckedNeg(Constant(0)),
        CheckedNeg(U64(1)),
        CheckedNeg(Bool(true)),
        CheckedCast(Type::U32, Bool(false)),
        CheckedCast(Type::Bool, I64(0)),
        CheckedCast(Type::Slot(1), U64(0)),
        CheckedCast(Type::RefSlot(2), Constant(1)),
        CheckedCast(Type::Ref(2), I32(0)),
        CheckedCast(Type::EnumPayload, Constant(1)),
        CheckedCast(Type::Struct(usize::MAX), I64(1)),
        CheckedCast(Type::Enum(usize::MAX), U64(1)),
        CheckedShr(Bool(true), Constant(0)),
        CheckedShl(I64(1), Bool(false)),
        CheckedAdd(Bool(false), Bool(false)),
        Less(Bool(false), Constant(0)),
    ] {
        reject(vec![Let(0, bad), Return(Constant(0))], 0);
    }
    for origin in [Null(2), Root(2), Resolve(1, Constant(0))] {
        for expr in [
            CheckedCast(Type::I64, Register(0)),
            CheckedNeg(Register(0)),
            CheckedShr(Register(0), Constant(1)),
            Equal(Register(0), Register(0)),
        ] {
            reject(vec![Let(0, origin), Let(1, expr), Return(Constant(0))], 1);
        }
    }
    for v in [I8(0), U8(0), I16(0), U16(0), I32(0), U64(1), I64(0)] {
        for op in [
            Write(0, v),
            Let(0, Resolve(1, v)),
            Let(0, Node(2, v)),
            Check(v),
            Abort(v),
            Return(v),
        ] {
            reject(vec![op, Retry], 0);
        }
        reject(
            vec![Let(0, Resolve(1, Constant(0))), WriteAt(0, v), Retry],
            1,
        );
    }
}

#[test]
fn g01_scalar_width_cannot_hide_mismatched_or_uninitialized_inline_results() {
    reject(
        vec![
            TypedInline {
                dst: 0,
                end: 2,
                result: Type::I64,
            },
            Return(U64(1)),
            Return(Constant(0)),
        ],
        1,
    );
    for expr in [CheckedCast(Type::U32, Register(0)), CheckedNeg(Register(0))] {
        let e = verify(
            vec![
                If {
                    condition: Bool(false),
                    end: 2,
                },
                Let(0, Copy(I64(0))),
                Let(1, expr),
                Return(Constant(0)),
            ],
            Type::U32,
        )
        .unwrap_err();
        assert_eq!((e.pc, e.reason), (Some(2), Error::Uninitialized));
    }
    for n in [15, 16, 17] {
        let p = Program {
            arguments: vec![Argument::Typed(Type::I64); n],
            instructions: vec![Return(Scalar(n - 1))],
        }
        .verify_typed(PoolPolicy::FreeList, Type::I64);
        if n > 16 {
            assert_eq!(p.unwrap_err().reason, Error::TooManyScalars);
        } else {
            assert!(p.is_ok());
        }
    }
}

#[test]
fn existing_integer_hash_and_budget_are_stable() {
    let p = verify(
        vec![Let(0, CheckedAdd(I32(-2), I32(3))), Return(Register(0))],
        Type::I32,
    )
    .unwrap();
    assert_eq!(p.longest_path(), 2);
    assert_eq!(p.program_hash(), 3036891895809848811);
}

#[test]
fn integer_literal_hashes_distinguish_sign_and_width() {
    let mut hashes = std::collections::HashSet::new();
    for value in [
        U8(0),
        I8(0),
        U16(0),
        I16(0),
        Constant(0),
        I32(0),
        U64(0),
        I64(0),
    ] {
        let p = verify(
            vec![Let(0, CheckedCast(Type::U32, value)), Return(Register(0))],
            Type::U32,
        )
        .unwrap();
        assert!(hashes.insert(p.program_hash()));
    }
}
