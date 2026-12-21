use stm_ir::{
    Argument::{Arena, Array, Pool, Typed},
    Arm, Definitions, EnumDef, Error,
    Expression::*,
    Instruction::{self, *},
    PoolPolicy, Program, Record as Group, StructDef, Type, TypeDef,
    Value::*,
    Values,
};

const E: Type = Type::Enum(0);
const OTHER: Type = Type::Enum(1);

fn definition(name: &str, count: usize, width: usize) -> TypeDef {
    TypeDef::Enum(EnumDef {
        name: name.into(),
        variants: (0..count)
            .map(|tag| StructDef {
                name: format!("V{tag}"),
                fields: (0..if tag == 0 { width - 1 } else { 0 })
                    .map(|i| (format!("f{i}"), Type::U32))
                    .collect(),
            })
            .collect(),
    })
}

fn values() -> Values {
    Values {
        definitions: Definitions::new(vec![definition("E", 2, 2), definition("Other", 2, 2)]),
        ..Values::default()
    }
}

fn arms(values: &mut Values, tags: &[(usize, usize)]) {
    values.arms.push(
        tags.iter()
            .map(|&(tag, start)| Arm { tag, start })
            .collect(),
    );
}

fn branch(end: usize, dst: usize, ty: Type) -> Instruction {
    Match {
        value: Scalar(0),
        id: 0,
        arms: 0,
        end,
        result: Some((dst, ty)),
    }
}

fn verify(
    instructions: Vec<Instruction>,
    values: Values,
    ty: Type,
) -> Result<stm_ir::VerifiedProgram, stm_ir::VerificationError> {
    Program {
        arguments: vec![Typed(E)],
        instructions,
    }
    .verify_values(PoolPolicy::FreeList, ty, values)
}

#[test]
fn forged_enum_tables_and_typed_inputs() {
    let table = |defs| Values {
        definitions: Definitions::new(defs),
        ..Values::default()
    };
    for n in [15, 16, 17] {
        for (count, width) in [(n, 2), (2, n)] {
            let p = verify(
                vec![Return(Scalar(0))],
                table(vec![definition("E", count, width)]),
                E,
            );
            assert_eq!(p.is_ok(), n <= 16);
        }
    }
    for defs in [
        vec![definition("E", 0, 2)],
        vec![definition("u32", 2, 2)],
        vec![definition("E", 2, 2), definition("E", 2, 2)],
        vec![
            definition("E", 2, 2),
            TypeDef::Struct(StructDef {
                name: "E".into(),
                fields: vec![("n".into(), Type::U32)],
            }),
        ],
    ] {
        assert_eq!(
            verify(vec![Retry], table(defs), E).unwrap_err().reason,
            Error::InvalidType
        );
    }
    for case in 0..7 {
        let TypeDef::Enum(mut d) = definition("E", 2, 2) else {
            unreachable!()
        };
        match case {
            0 => d.variants[0].name = "V1".into(),
            1 => d.variants[1].name = "Cafe\u{301}".into(),
            2 => d.variants[0].fields.push(("f0".into(), Type::Bool)),
            3 => d.variants[0].fields[0].1 = E,
            4 => d.variants[0].fields[0].1 = Type::Ref(0),
            5 => d.variants[0].fields[0].1 = Type::EnumPayload,
            _ => d.variants[0].fields[0].1 = Type::Struct(1),
        }
        assert_eq!(
            verify(vec![Retry], table(vec![TypeDef::Enum(d)]), E)
                .unwrap_err()
                .reason,
            Error::InvalidType
        );
    }
    for result in [
        Type::Struct(0),
        Type::EnumPayload,
        Type::Enum(usize::MAX),
        OTHER,
    ] {
        assert!(verify(vec![Return(Scalar(0))], values(), result).is_err());
    }
    let p = Program {
        arguments: vec![Typed(E); 9],
        instructions: vec![Retry],
    };
    assert_eq!(
        p.verify_values(PoolPolicy::FreeList, E, values())
            .unwrap_err()
            .reason,
        Error::TooManyScalars
    );
}

#[test]
fn construction_checks_tags_order_count_and_initialized_scalars() {
    let make = |dst, id, tag| Construct {
        dst,
        id,
        tag,
        fields: 0,
    };
    let fields = |ops| {
        let mut v = values();
        v.payloads.push(ops);
        v
    };
    let ok = || fields(vec![(0, Constant(9))]);
    let p = verify(
        vec![
            make(0, 0, 0),
            CopyEnum {
                dst: 2,
                id: 0,
                value: Register(0),
            },
            Return(Register(2)),
        ],
        ok(),
        E,
    )
    .unwrap();
    assert_eq!((p.longest_path(), p.registers().len()), (3, 4));
    for op in [
        make(0, 0, usize::MAX),
        make(0, usize::MAX, 0),
        make(usize::MAX, 0, 0),
        make(0, 0, 1),
    ] {
        let error = verify(vec![op, Return(Register(0))], ok(), E).unwrap_err();
        assert_eq!(error.pc, Some(0));
    }
    for bad in [
        vec![],
        vec![(1, Constant(2))],
        vec![(0, Bool(true))],
        vec![(0, Register(0))],
        vec![(0, Scalar(0))],
        vec![(0, Component(0, 0))],
        vec![(0, Payload(0, 0))],
        vec![(0, Constant(1)), (0, Constant(2))],
    ] {
        assert!(verify(vec![make(0, 0, 0), Return(Register(0))], fields(bad), E).is_err());
    }
    let error = verify(
        vec![
            If {
                condition: Bool(true),
                end: 2,
            },
            Let(0, Copy(Constant(1))),
            make(1, 0, 0),
            Return(Register(1)),
        ],
        fields(vec![(0, Register(0))]),
        E,
    )
    .unwrap_err();
    assert_eq!((error.pc, error.reason), (Some(2), Error::Uninitialized));
    for op in [
        Return(Register(1)),
        Let(2, Copy(Register(0))),
        Let(2, Not(Register(0))),
        Let(2, Equal(Register(0), Bool(false))),
        CopyEnum {
            dst: 2,
            id: 1,
            value: Register(0),
        },
        CopyEnum {
            dst: 2,
            id: 0,
            value: Constant(0),
        },
        CopyEnum {
            dst: 2,
            id: 0,
            value: Register(1),
        },
    ] {
        assert_eq!(
            verify(vec![make(0, 0, 0), op, Retry], ok(), E)
                .unwrap_err()
                .pc,
            Some(1)
        );
    }
}

#[test]
fn reject_non_exhaustive_duplicate_backward_overlapping_or_unreachable_arms() {
    let body = |m| {
        vec![
            m,
            Yield(Payload(1, 0)),
            Yield(Constant(0)),
            Return(Register(0)),
        ]
    };
    let m = branch(3, 0, Type::U32);
    let v = |edges: &[(usize, usize)]| {
        let mut v = values();
        arms(&mut v, edges);
        v
    };
    let good = || v(&[(0, 1), (1, 2)]);
    assert_eq!(
        verify(body(m), good(), Type::U32).unwrap().longest_path(),
        3
    );
    for edges in [
        vec![],
        vec![(0, 1)],
        vec![(1, 1), (1, 2)],
        vec![(0, 1), (2, 2)],
        vec![(0, 1), (usize::MAX, 2)],
        vec![(0, 0), (1, 2)],
        vec![(0, 2), (1, 1)],
        vec![(0, 1), (1, 1)],
        vec![(0, 1), (1, 3)],
        vec![(0, 1), (1, usize::MAX)],
        vec![(0, 1), (1, 2), (0, 3)],
    ] {
        let error = verify(body(m), v(&edges), Type::U32).unwrap_err();
        assert_eq!((error.pc, error.reason), (Some(0), Error::InvalidBranch));
    }
    for end in [0, 1, 2, 4, usize::MAX] {
        assert_eq!(
            verify(body(branch(end, 0, Type::U32)), good(), Type::U32)
                .unwrap_err()
                .reason,
            Error::InvalidBranch
        );
    }
    for op in [
        branch(3, usize::MAX, Type::U32),
        branch(3, 0, E),
        branch(3, 0, Type::EnumPayload),
        Match {
            value: Constant(0),
            id: 0,
            arms: 0,
            end: 3,
            result: None,
        },
        Match {
            value: Scalar(0),
            id: 1,
            arms: 0,
            end: 3,
            result: None,
        },
        Match {
            value: Scalar(0),
            id: 0,
            arms: usize::MAX,
            end: 3,
            result: None,
        },
        Match {
            value: Scalar(0),
            id: 0,
            arms: 0,
            end: 3,
            result: None,
        },
    ] {
        assert!(verify(body(op), good(), Type::U32).is_err());
    }
    for second in [
        Yield(Payload(1, 0)),
        Yield(Payload(2, 0)),
        Yield(Register(0)),
        Yield(Bool(true)),
        Check(Bool(true)),
    ] {
        assert_eq!(
            verify(
                vec![m, Yield(Payload(1, 0)), second, Return(Register(0))],
                good(),
                Type::U32
            )
            .unwrap_err()
            .pc,
            Some(2)
        );
    }
    for first in [
        Yield(Payload(1, 1)),
        Yield(Payload(2, 0)),
        Check(Bool(true)),
        Yield(Payload(usize::MAX, 0)),
    ] {
        assert_eq!(
            verify(
                vec![m, first, Yield(Constant(0)), Return(Register(0))],
                good(),
                Type::U32
            )
            .unwrap_err()
            .pc,
            Some(1)
        );
    }
    assert_eq!(
        verify(
            vec![m, Retry, Retry, Return(Constant(0))],
            good(),
            Type::U32
        )
        .unwrap_err()
        .reason,
        Error::MissingExit
    );
}

#[test]
fn forbid_entry_fallthrough_and_helper_to_arm_escape() {
    let condition = Bool(true);
    let m = branch(4, 0, Type::U32);
    let v = || {
        let mut v = values();
        arms(&mut v, &[(0, 1), (1, 3)]);
        v
    };
    for op in [
        If { condition, end: 3 },
        If { condition, end: 4 },
        Inline { dst: 0, end: 3 },
        Yield(Constant(0)),
    ] {
        let error = verify(
            vec![
                m,
                op,
                Yield(Constant(0)),
                Yield(Constant(1)),
                Return(Register(0)),
            ],
            v(),
            Type::U32,
        )
        .unwrap_err();
        assert_eq!((error.pc, error.reason), (Some(1), Error::InvalidBranch));
    }
    let mut a = values();
    arms(&mut a, &[(0, 2), (1, 3)]);
    assert_eq!(
        verify(
            vec![
                If { condition, end: 3 },
                m,
                Yield(Constant(0)),
                Yield(Constant(1)),
                Return(Register(0))
            ],
            a,
            Type::U32
        )
        .unwrap_err()
        .reason,
        Error::InvalidBranch
    );
    let mut a = values();
    arms(&mut a, &[(0, 1), (1, 4)]);
    let error = verify(
        vec![
            branch(5, 1, Type::U32),
            Inline { dst: 0, end: 3 },
            Yield(Constant(0)),
            Yield(Constant(1)),
            Yield(Constant(2)),
            Return(Register(1)),
        ],
        a,
        Type::U32,
    )
    .unwrap_err();
    assert_eq!((error.pc, error.reason), (Some(2), Error::InvalidBranch));
    for v in [Payload(1, 0), Register(0)] {
        let mut a = values();
        arms(&mut a, &[(0, 1), (1, 3)]);
        let error = verify(
            vec![
                branch(4, 1, Type::U32),
                Let(0, Copy(Payload(1, 0))),
                Yield(Register(0)),
                Retry,
                Return(v),
            ],
            a,
            Type::U32,
        )
        .unwrap_err();
        assert_eq!((error.pc, error.reason), (Some(4), Error::Uninitialized));
    }
}

#[test]
fn yield_cannot_export_slots_refs_or_private_management_temporaries() {
    for (arg, expr, reg, expected) in [
        (
            Array(1, Type::U32),
            Resolve(1, Constant(0)),
            0,
            Error::TypeMismatch,
        ),
        (Arena(1), Node(1, Constant(0)), 0, Error::TypeMismatch),
        (Pool(1), Root(1), 0, Error::TypeMismatch),
        (Pool(1), Alloc(1), 0, Error::TypeMismatch),
        (Pool(1), Alloc(1), 1, Error::InvalidRegister),
    ] {
        let mut v = values();
        arms(&mut v, &[(0, 1), (1, 3)]);
        let p = Program {
            arguments: vec![Typed(E), arg],
            instructions: vec![
                branch(4, 1, Type::U32),
                Let(0, expr),
                Yield(Register(reg)),
                Retry,
                Return(Register(1)),
            ],
        };
        let error = p
            .verify_values(PoolPolicy::FreeList, Type::U32, v)
            .unwrap_err();
        assert_eq!((error.pc, error.reason), (Some(2), expected));
    }
    for ty in [
        Type::Slot(1),
        Type::RefSlot(1),
        Type::Ref(1),
        Type::Struct(0),
    ] {
        let mut v = values();
        arms(&mut v, &[(0, 1), (1, 2)]);
        assert_eq!(
            verify(vec![branch(3, 0, ty), Retry, Retry, Retry], v, E)
                .unwrap_err()
                .reason,
            Error::TypeMismatch
        );
    }
}

#[test]
fn cannot_hide_uninitialized_or_arm_local_components_in_records() {
    for (pc, field, second, ret, expected) in [
        (
            1,
            Register(0),
            Retry,
            Return(Constant(0)),
            Error::InvalidRegister,
        ),
        (
            1,
            Payload(1, 0),
            Yield(Record(0)),
            Return(Constant(0)),
            Error::Uninitialized,
        ),
        (
            1,
            Constant(0),
            Retry,
            Return(Record(0)),
            Error::Uninitialized,
        ),
    ] {
        let mut v = values();
        v.definitions = Definitions::new(vec![
            definition("E", 2, 2),
            TypeDef::Struct(StructDef {
                name: "S".into(),
                fields: vec![("n".into(), Type::U32)],
            }),
        ]);
        v.records.push(Group {
            pc,
            id: 1,
            fields: vec![(0, field)].into(),
        });
        arms(&mut v, &[(0, 1), (1, 2)]);
        let error = verify(
            vec![branch(3, 0, Type::Struct(1)), Yield(Record(0)), second, ret],
            v,
            Type::Struct(1),
        )
        .unwrap_err();
        assert_eq!(error.reason, expected);
    }
}

#[test]
fn charge_one_per_whole_enum_and_check_join_width_before_shifting() {
    for n in [63, 64, 65] {
        let locals = n - 2;
        let mut v = values();
        arms(&mut v, &[(0, locals + 1), (1, locals + 2)]);
        let mut code = (0..locals)
            .map(|i| Let(i, Copy(Constant(0))))
            .collect::<Vec<_>>();
        code.extend([
            branch(locals + 3, locals, E),
            Yield(Scalar(0)),
            Yield(Scalar(0)),
            Return(Register(locals)),
        ]);
        let p = verify(code, v, E);
        if n <= 64 {
            assert_eq!(p.unwrap().registers().len(), n);
        } else {
            assert_eq!(p.unwrap_err().reason, Error::TooManyRegisters);
        }
    }
    for n in [255, 256, 257] {
        let mut v = values();
        arms(&mut v, &[(0, 1), (1, n - 2)]);
        let mut code = vec![branch(n - 1, 0, E)];
        code.extend(std::iter::repeat_n(Check(Bool(true)), n - 4));
        code.extend([Yield(Scalar(0)), Yield(Scalar(0)), Return(Register(0))]);
        let p = verify(code, v, E);
        if n <= 256 {
            let p = p.unwrap();
            assert_eq!((p.expanded_len(), p.longest_path()), (n, n - 1));
        } else {
            assert_eq!(p.unwrap_err().reason, Error::TooManyInstructions);
        }
    }
}
