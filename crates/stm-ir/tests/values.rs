use stm_ir::{
    Argument, Error, Expression::*, Instruction::*, PoolPolicy, Program, Record as Group,
    StructDef, Type, Value::*, Values,
};

fn definition(name: &str, width: usize) -> StructDef {
    StructDef {
        name: name.into(),
        fields: (0..width).map(|i| (format!("f{i}"), Type::U32)).collect(),
    }
}

fn values(pc: usize, fields: Vec<(usize, stm_ir::Value)>) -> Values {
    Values {
        definitions: vec![definition("Pair", 2), definition("Other", 2)].into(),
        mentions: vec![],
        arms: vec![],
        payloads: vec![],
        records: vec![Group {
            pc,
            id: 0,
            fields: fields.into(),
        }],
    }
}

#[test]
fn reject_invalid_tables_including_unused_entries() {
    let verify = |d| {
        Program {
            arguments: vec![],
            instructions: vec![Retry],
        }
        .verify_values(
            PoolPolicy::FreeList,
            Type::U32,
            Values {
                definitions: d,
                mentions: vec![],
                arms: vec![],
                payloads: vec![],
                records: vec![],
            },
        )
    };
    for name in [
        "", "bad-name", "self", "Stm", "bool", "_", "Var", "write", "gen",
    ] {
        assert_eq!(
            verify(vec![definition(name, 1)].into()).unwrap_err().reason,
            Error::InvalidType
        );
    }
    for ty in [
        Type::Ref(0),
        Type::Slot(1),
        Type::RefSlot(2),
        Type::Struct(0),
        Type::Struct(usize::MAX),
    ] {
        let mut d = definition("Data", 1);
        d.fields[0].1 = ty;
        assert_eq!(
            verify(vec![d].into()).unwrap_err().reason,
            Error::InvalidType
        );
    }
    let mut duplicate = definition("Data", 2);
    duplicate.fields[1].0 = "f0".into();
    for d in [
        vec![duplicate],
        vec![definition("X", 1), definition("X", 2)],
        vec![definition("Empty", 0)],
        vec![definition("Wide", 17)],
    ] {
        assert_eq!(verify(d.into()).unwrap_err().reason, Error::InvalidType);
    }
}

#[test]
fn forged_group_shape_type_order_and_escaping_references() {
    let verify = |v, ty| {
        Program {
            arguments: vec![Argument::Typed(Type::Struct(0))],
            instructions: vec![Return(Record(0))],
        }
        .verify_values(PoolPolicy::FreeList, ty, v)
    };
    let good = || values(0, vec![(0, Component(0, 0)), (1, Component(0, 1))]);
    verify(good(), Type::Struct(0)).unwrap();
    for ty in [
        Type::U32,
        Type::Struct(1),
        Type::Struct(usize::MAX),
        Type::Ref(0),
    ] {
        assert!(verify(good(), ty).is_err());
    }
    for fields in [
        vec![],
        vec![(0, Constant(1))],
        vec![(0, Constant(1)), (0, Constant(2))],
        vec![(1, Constant(1)), (0, Constant(2))],
        vec![(0, Bool(false)), (1, Constant(2))],
        vec![(0, Record(0)), (1, Constant(2))],
        vec![(0, Component(0, 2)), (1, Constant(2))],
        vec![(0, Component(usize::MAX, 0)), (1, Constant(2))],
        vec![(0, Register(usize::MAX)), (1, Constant(2))],
    ] {
        assert!(verify(values(0, fields), Type::Struct(0)).is_err());
    }
    for expr in [Null(0), Root(0)] {
        let p = Program {
            arguments: vec![Argument::Arena(2)],
            instructions: vec![Let(0, expr), Return(Record(0))],
        };
        assert_eq!(
            p.verify_values(
                PoolPolicy::FreeList,
                Type::Struct(0),
                values(1, vec![(0, Register(0)), (1, Constant(1))])
            )
            .unwrap_err()
            .reason,
            Error::TypeMismatch
        );
    }
}

#[test]
fn groups_cannot_escape_branches_or_inline_frames() {
    for instructions in [
        vec![
            If {
                condition: Bool(true),
                end: 3,
            },
            Let(0, Copy(Constant(4))),
            Check(Bool(true)),
            Return(Record(0)),
        ],
        vec![
            Inline { dst: 0, end: 3 },
            Let(1, Copy(Constant(4))),
            Return(Constant(0)),
            Return(Record(0)),
        ],
    ] {
        let inner = usize::from(matches!(instructions[0], Inline { .. }));
        let p = Program {
            arguments: vec![],
            instructions,
        };
        let error = p
            .verify_values(
                PoolPolicy::FreeList,
                Type::Struct(0),
                values(2, vec![(0, Register(inner)), (1, Constant(0))]),
            )
            .unwrap_err();
        assert_eq!((error.pc, error.reason), (Some(3), Error::Uninitialized));
    }
    let p = Program {
        arguments: vec![],
        instructions: vec![
            TypedInline {
                dst: 0,
                end: 2,
                result: Type::Struct(0),
            },
            Return(Record(0)),
            Return(Record(0)),
        ],
    };
    assert_eq!(
        p.verify_values(
            PoolPolicy::FreeList,
            Type::Struct(0),
            values(1, vec![(0, Constant(0)), (1, Register(1))])
        )
        .unwrap_err()
        .reason,
        Error::Uninitialized
    );
}

#[test]
fn width_and_register_range_checked_before_setting_initialization_bits() {
    for width in [15, 16, 17] {
        let p = Program {
            arguments: vec![Argument::Typed(Type::Struct(0))],
            instructions: vec![Retry],
        };
        let v = Values {
            definitions: vec![definition("Data", width)].into(),
            mentions: vec![],
            arms: vec![],
            payloads: vec![],
            records: vec![],
        };
        assert_eq!(
            p.verify_values(PoolPolicy::FreeList, Type::U32, v).is_ok(),
            width <= 16
        );
    }
    for n in [63, 64, 65] {
        let dst = n - 2;
        let mut instructions = (0..dst)
            .map(|i| Let(i, Copy(Constant(1))))
            .collect::<Vec<_>>();
        instructions.extend([
            TypedInline {
                dst,
                end: dst + 2,
                result: Type::Struct(0),
            },
            Return(Record(0)),
            Return(Record(1)),
        ]);
        let mut v = values(dst + 1, vec![(0, Constant(1)), (1, Constant(2))]);
        v.records.push(Group {
            pc: dst + 2,
            id: 0,
            fields: vec![(0, Register(dst)), (1, Register(dst + 1))].into(),
        });
        let p = Program {
            arguments: vec![],
            instructions,
        }
        .verify_values(PoolPolicy::FreeList, Type::Struct(0), v);
        if n <= 64 {
            assert_eq!(p.unwrap().registers().len(), n);
        } else {
            assert_eq!(p.unwrap_err().reason, Error::TooManyRegisters);
        }
    }
    for n in [255, 256, 257] {
        let mut instructions = vec![Check(Bool(true)); n - 1];
        instructions.push(Return(Record(0)));
        let p = Program {
            arguments: vec![],
            instructions,
        }
        .verify_values(
            PoolPolicy::FreeList,
            Type::Struct(0),
            values(n - 1, vec![(0, Constant(1)), (1, Constant(2))]),
        );
        if n <= 256 {
            assert_eq!(p.unwrap().expanded_len(), n);
        } else {
            assert_eq!(p.unwrap_err().reason, Error::TooManyInstructions);
        }
    }
}

#[test]
fn even_constant_records_are_scoped() {
    for instruction in [
        If {
            condition: Bool(true),
            end: 2,
        },
        Inline { dst: 0, end: 2 },
    ] {
        let inner = match instruction {
            If { .. } => Check(Bool(true)),
            _ => Return(Constant(1)),
        };
        let p = Program {
            arguments: vec![],
            instructions: vec![instruction, inner, Return(Record(0))],
        };
        let v = values(1, vec![(0, Constant(0)), (1, Constant(1))]);
        let error = p
            .verify_values(PoolPolicy::FreeList, Type::Struct(0), v)
            .unwrap_err();
        assert_eq!((error.pc, error.reason), (Some(2), Error::Uninitialized));
    }
}

#[test]
fn malformed_tables_and_non_values_have_no_components() {
    let v = Values::default();
    for ty in [
        Type::Struct(usize::MAX),
        Type::Slot(1),
        Type::NodeRef(0),
        Type::RefSlot(0),
    ] {
        assert!(v.components(ty).is_none());
    }
    let mut bad_field = definition("Data", 1);
    bad_field.fields[0].0 = "e\u{301}".into();
    for d in [
        definition("Cafe\u{301}", 1),
        definition("K", 1),
        bad_field,
        definition("Empty", 0),
    ] {
        let values = Values {
            definitions: vec![d].into(),
            mentions: vec![],
            arms: vec![],
            payloads: vec![],
            records: vec![],
        };
        assert!(values.components(Type::Struct(0)).is_none());
        let p = Program {
            arguments: vec![],
            instructions: vec![Retry],
        };
        assert_eq!(
            p.verify_values(PoolPolicy::FreeList, Type::U32, values)
                .unwrap_err()
                .reason,
            Error::InvalidType
        );
    }
}

#[test]
fn discarded_type_uses_are_checked_but_never_create_operands() {
    let verify = |mentions, exit| {
        Program {
            arguments: vec![],
            instructions: vec![Check(Bool(true)), exit],
        }
        .verify_values(
            PoolPolicy::FreeList,
            Type::Struct(0),
            Values {
                definitions: vec![definition("Pair", 2)].into(),
                mentions,
                arms: vec![],
                payloads: vec![],
                records: vec![],
            },
        )
    };
    for mentions in [vec![(0, usize::MAX)], vec![(2, 0)], vec![(1, 0), (0, 0)]] {
        assert_eq!(
            verify(mentions, Retry).unwrap_err().reason,
            Error::InvalidType
        );
    }
    assert_eq!(
        verify(vec![(0, 0)], Return(Record(0))).unwrap_err().reason,
        Error::InvalidArgument
    );
    assert_eq!(verify(vec![(0, 0)], Retry).unwrap().longest_path(), 2);
}
