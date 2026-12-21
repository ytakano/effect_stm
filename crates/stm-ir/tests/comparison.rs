use stm_ir::{
    Argument,
    CompareOp::{self, *},
    Comparison, Definitions, EnumDef, Error,
    Expression::{self, *},
    Instruction::{Let, Return},
    PoolPolicy, Program, Record, StructDef, Type, TypeDef,
    Value::{self, *},
    Values,
    containers::{Binary, Kind, Shared, Step, Store, Ty},
};

const OPS: [(CompareOp, Binary); 6] = [
    (Eq, Binary::Eq),
    (Ne, Binary::Ne),
    (Lt, Binary::Lt),
    (Le, Binary::Le),
    (Gt, Binary::Gt),
    (Ge, Binary::Ge),
];

fn record(name: &str, fields: &[Type]) -> StructDef {
    StructDef {
        name: name.into(),
        fields: fields
            .iter()
            .enumerate()
            .map(|(i, &ty)| (format!("f{i}"), ty))
            .collect(),
    }
}

fn choice(ty: Type) -> TypeDef {
    TypeDef::Enum(EnumDef {
        name: "Choice".into(),
        variants: vec![record("Z", &[]), record("A", &[Type::Bool, ty])],
    })
}

#[test]
fn capabilities_cover_nested_values_and_reject_invalid_definitions() {
    use Comparison::{Equality, None, Partial, Total};
    let defs = Definitions::new(vec![
        choice(Type::I64),
        TypeDef::Struct(record("Pair", &[Type::I8, Type::U32])),
        TypeDef::Struct(record("Outer", &[Type::Enum(0), Type::Struct(1)])),
        TypeDef::Struct(record("Link", &[Type::Enum(0), Type::NodeRef(3)])),
    ]);
    for ty in [
        Type::U8,
        Type::U16,
        Type::U32,
        Type::U64,
        Type::I8,
        Type::I16,
        Type::I32,
        Type::I64,
        Type::Bool,
        Type::Enum(0),
        Type::Struct(1),
        Type::Struct(2),
    ] {
        assert_eq!(defs.comparison(ty), Total);
    }
    for ty in [
        Type::Struct(3),
        Type::Ref(0),
        Type::NodeRef(3),
        Type::Slot(0),
        Type::EnumPayload,
        Type::Struct(0),
        Type::Enum(1),
        Type::Enum(usize::MAX),
    ] {
        assert_eq!(defs.comparison(ty), None);
    }
    for (op, binary) in OPS {
        assert_eq!(binary.compare_op(), Some(op));
        assert!(Total.allows(op) && Partial.allows(op));
        assert_eq!(Equality.allows(op), matches!(op, Eq | Ne));
        assert!(!None.allows(op));
    }
    assert!(Binary::BitOr.compare_op().is_none());
    for bad in [
        vec![choice(Type::NodeRef(0))],
        vec![TypeDef::Struct(record("A", &[Type::NodeRef(1)]))],
        vec![
            TypeDef::Struct(record("A", &[Type::Struct(1)])),
            TypeDef::Struct(record("B", &[Type::Struct(0)])),
        ],
        vec![TypeDef::Struct(record("A", &[Type::Struct(usize::MAX)]))],
    ] {
        let defs = Definitions::new(bad);
        assert!(!defs.is_valid());
        assert_eq!(defs.comparison(Type::Struct(0)), None);
        assert_eq!(defs.comparison(Type::Enum(0)), None);
    }
}

#[test]
fn operators_normalize_and_preserve_the_single_step_charge() {
    let verify = |expr: Expression| {
        Program {
            arguments: vec![],
            instructions: vec![Let(0, expr), Return(Register(0))],
        }
        .verify_typed(PoolPolicy::FreeList, Type::Bool)
    };
    for (a, b) in [(Bool(false), Bool(true)), (Constant(1), Constant(2))] {
        let mut hashes = std::collections::HashSet::new();
        for (op, _) in OPS {
            let p = verify(Compare(op, a, b)).unwrap();
            assert_eq!(p.longest_path(), 2);
            assert!(hashes.insert(p.program_hash()));
            if matches!(op, Eq | Lt) {
                let legacy = verify(if op == Eq { Equal(a, b) } else { Less(a, b) }).unwrap();
                assert_eq!(p.instructions(), legacy.instructions());
                assert_eq!(p.program_hash(), legacy.program_hash());
            }
            assert_eq!(
                verify(Compare(op, a, I32(1))).unwrap_err().reason,
                Error::TypeMismatch
            );
        }
    }
}

#[test]
fn aggregate_operands_are_nominal_and_hash_their_declarations() {
    let verify = |defs, other, op| {
        Program {
            arguments: vec![
                Argument::Typed(Type::Enum(0)),
                Argument::Typed(Type::Enum(other)),
            ],
            instructions: vec![
                Let(0, Compare(op, Scalar(0), Scalar(1))),
                Return(Register(0)),
            ],
        }
        .verify_values(
            PoolPolicy::FreeList,
            Type::Bool,
            Values {
                definitions: Definitions::new(defs),
                ..Values::default()
            },
        )
    };
    let TypeDef::Enum(mut reversed) = choice(Type::I64) else {
        unreachable!()
    };
    let mut other = reversed.clone();
    other.name = "Other".into();
    reversed.variants.reverse();
    for (op, _) in OPS {
        let hash = verify(vec![choice(Type::I64)], 0, op)
            .unwrap()
            .program_hash();
        for decl in [choice(Type::U64), TypeDef::Enum(reversed.clone())] {
            assert_ne!(hash, verify(vec![decl], 0, op).unwrap().program_hash());
        }
        assert_eq!(
            verify(vec![choice(Type::I64), TypeDef::Enum(other.clone())], 1, op)
                .unwrap_err()
                .reason,
            Error::TypeMismatch
        );
    }
}

#[test]
fn neither_references_nor_records_containing_them_are_values_for_comparison() {
    let values = Values {
        definitions: vec![record("Link", &[Type::U32, Type::NodeRef(0)])].into(),
        records: vec![Record {
            pc: 1,
            id: 0,
            fields: vec![(0, Constant(1)), (1, Register(0))].into(),
        }],
        ..Values::default()
    };
    let verify = |expr| {
        Program {
            arguments: vec![Argument::TypedArena(2, 0)],
            instructions: vec![Let(0, Null(0)), Let(1, expr), Return(Register(1))],
        }
        .verify_values(PoolPolicy::FreeList, Type::Bool, values.clone())
    };
    verify(SameRef(Register(0), Register(0))).unwrap();
    for v in [Register(0), Value::Record(0)] {
        for (op, _) in OPS {
            let error = verify(Compare(op, v, v)).unwrap_err();
            assert_eq!((error.pc, error.reason), (Some(1), Error::TypeMismatch));
        }
    }
}

#[test]
fn store_checks_keys_and_revalidates_binary_steps() {
    let defs = Definitions::new(vec![
        choice(Type::U64),
        TypeDef::Struct(record("Link", &[Type::U32, Type::NodeRef(1)])),
        TypeDef::Struct(record("Pair", &[Type::U32, Type::U32])),
    ]);
    let tree = |ty| Kind::Tree(ty, None, 4, 2);
    let shared = |ty| {
        Store::shared(
            defs.clone(),
            &[Shared {
                kind: tree(ty),
                capacity: 4,
                initial: None,
            }],
        )
    };
    for ty in [
        Ty::Unit,
        Ty::Value(Type::Ref(0)),
        Ty::Value(Type::Struct(1)),
        Ty::FixedStr(0),
        Ty::FixedStr(125),
    ] {
        assert_eq!(ty.comparison(&defs), Comparison::None);
        assert!(Store::new(defs.clone(), &[tree(ty)], 4).is_none());
        assert!(shared(ty).is_none());
    }
    let boolean = Ty::Value(Type::Bool);
    for ty in [
        Ty::SymbolId,
        Ty::FixedStr(124),
        Ty::Value(Type::Enum(0)),
        Ty::Value(Type::Struct(2)),
        boolean,
    ] {
        assert_eq!(ty.comparison(&defs), Comparison::Total);
        let store = shared(ty).unwrap();
        for (_, op) in OPS {
            let code = [
                Step::Param(0),
                Step::Param(1),
                Step::Binary(op, 0, 1),
                Step::Return(2),
            ];
            let bounds = store.verify_shared(&[ty, ty], boolean, &code).unwrap();
            assert_eq!(bounds.ticks, 2);
            for invalid in [
                Ty::Unit,
                Ty::Value(Type::Ref(0)),
                Ty::Value(Type::Struct(1)),
            ] {
                assert!(
                    store
                        .verify_shared(&[invalid, invalid], boolean, &code)
                        .is_none()
                );
            }
            assert!(
                store
                    .verify_shared(&[ty, Ty::FixedStr(1)], boolean, &code)
                    .is_none()
            );
        }
    }
}

#[test]
fn record_comparison_hashes_field_order_even_for_equal_widths() {
    let hash = |definition: StructDef| {
        Program {
            arguments: vec![],
            instructions: vec![
                Let(0, Compare(Le, Value::Record(0), Value::Record(0))),
                Return(Register(0)),
            ],
        }
        .verify_values(
            PoolPolicy::FreeList,
            Type::Bool,
            Values {
                definitions: vec![definition].into(),
                records: vec![Record {
                    pc: 0,
                    id: 0,
                    fields: vec![(0, Constant(3)), (1, Constant(5))].into(),
                }],
                ..Values::default()
            },
        )
        .unwrap()
        .program_hash()
    };
    let mut pair = record("Pair", &[Type::U32, Type::U32]);
    let original = hash(pair.clone());
    pair.fields.reverse();
    assert_ne!(original, hash(pair));
}
