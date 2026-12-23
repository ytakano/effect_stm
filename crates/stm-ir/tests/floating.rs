use std::collections::HashSet;
use stm_ir::{
    Argument::{self, Arena, Array, Pool, SegmentedPool, Typed, TypedArena, TypedPool, Var},
    CompareOp, Comparison, Definitions, EnumDef, Error,
    Expression::{self, *},
    Instruction::*,
    NodeStep::*,
    PoolPolicy::FreeList,
    Program, StructDef, Type, TypeDef,
    Value::{self, *},
    Values, VerificationError, VerifiedProgram,
    containers::{Binary, Kind, Method, Operation, Shared, Step, Store, Ty, program_hash},
};

const WIDTHS: [(Type, Value, usize); 2] = [
    (Type::F32, F32Bits(0xff80_1234), 1),
    (Type::F64, F64Bits(0x7ff0_0000_0000_1234), 2),
];

const COMPARISONS: [(CompareOp, Binary); 6] = [
    (CompareOp::Eq, Binary::Eq),
    (CompareOp::Ne, Binary::Ne),
    (CompareOp::Lt, Binary::Lt),
    (CompareOp::Le, Binary::Le),
    (CompareOp::Gt, Binary::Gt),
    (CompareOp::Ge, Binary::Ge),
];

fn expression(expr: Expression, output: Type) -> Result<VerifiedProgram, VerificationError> {
    Program {
        arguments: vec![],
        instructions: vec![Let(0, expr), Return(Register(0))],
    }
    .verify_typed(FreeList, output)
}

#[test]
fn arithmetic_and_comparisons_are_pure_and_preserve_operand_widths() {
    let mut hashes = HashSet::new();
    for (ty, v, _) in WIDTHS {
        assert!(ty.is_scalar() && ty.is_float() && !ty.is_integer());
        assert_eq!(Values::default().width(ty), Some(1));
        assert_eq!(v.literal_type(), Some(ty));
        let arithmetic = [
            Copy(v),
            FloatNeg(v),
            FloatAdd(v, v),
            FloatSub(v, v),
            FloatMul(v, v),
            FloatDiv(v, v),
        ];
        for (expr, output) in arithmetic.into_iter().map(|e| (e, ty)).chain(
            COMPARISONS
                .into_iter()
                .map(|(op, _)| (Compare(op, v, v), Type::Bool)),
        ) {
            let p = expression(expr, output).unwrap();
            assert!(p.effects().is_pure());
            assert_eq!(p.longest_path(), 2);
            assert_eq!(p.registers(), &[output]);
            assert!(hashes.insert(p.program_hash()));
        }
        for bad in [
            CheckedAdd(v, v),
            CheckedSub(v, v),
            CheckedMul(v, v),
            CheckedDiv(v, v),
            CheckedRem(v, v),
            CheckedNeg(v),
            Not(v),
            BitAnd(v, v),
            BitOr(v, v),
            BitXor(v, v),
            CheckedShl(v, Constant(1)),
            CheckedShr(Constant(1), v),
            CheckedCast(ty, v),
            CheckedCast(ty, I32(1)),
            CheckedCast(Type::U32, v),
            FloatAdd(v, Constant(1)),
            FloatDiv(I32(1), I32(2)),
            FloatNeg(I64(-1)),
            FloatMul(F32Bits(0), F64Bits(0)),
            FloatSub(F64Bits(0), F32Bits(0)),
            Less(F32Bits(0), F64Bits(0)),
            Equal(v, U64(0)),
        ] {
            let e = expression(bad, ty).unwrap_err();
            assert_eq!((e.pc, e.reason), (Some(0), Error::TypeMismatch), "{bad:?}");
        }
        for step in [Abort(v), Check(v), Let(0, Resolve(0, v)), Return(v)] {
            let error = Program {
                arguments: vec![Array(1, ty)],
                instructions: vec![step, Retry],
            }
            .verify()
            .unwrap_err();
            assert_eq!((error.pc, error.reason), (Some(0), Error::TypeMismatch));
        }
    }
}

fn store(declarations: Definitions, kind: Kind) -> Option<Store> {
    Store::shared(
        declarations,
        &[Shared {
            kind,
            capacity: if matches!(kind, Kind::Value(_, None)) {
                1
            } else {
                4
            },
            initial: None,
        }],
    )
}

#[test]
fn shared_and_explicit_code_recheck_float_expressions_and_bounds() {
    use Binary::*;
    for (ty, value, n) in WIDTHS {
        let t = Ty::Value(ty);
        let kind = Kind::Value(t, None);
        for store in [
            store(Definitions::default(), kind).unwrap(),
            Store::new(Definitions::default(), &[kind], 0).unwrap(),
        ] {
            let call = |method, args| {
                Step::Call(
                    Operation {
                        field: 0,
                        method,
                        limit: None,
                    },
                    args,
                )
            };
            let code = [
                Step::Param(0),
                Step::Literal(value),
                Step::Neg(0),
                Step::Binary(Add, 1, 2),
                Step::Binary(Sub, 3, 1),
                Step::Binary(Mul, 4, 0),
                Step::Binary(Div, 5, 0),
                call(Method::Write, vec![6]),
                call(Method::Read, vec![]),
                Step::Return(8),
            ];
            let (b, result_types) = store.verify_with_types(&[t], t, &code).unwrap();
            assert_eq!(result_types, [t; 5]);
            let words = n as u32;
            assert_eq!(b.reads, words + u32::from(store.shared_layout().is_none()));
            assert_eq!(b.writes, words);
            assert_eq!(b.ticks, 8 + 3 * words);
            assert_eq!(b.temp_words, 64 + 9 * words);
            for (_, op) in COMPARISONS {
                let code = [Step::Param(0), Step::Binary(op, 0, 0), Step::Return(1)];
                let boolean = Ty::Value(Type::Bool);
                let (bounds, types) = store.verify_with_types(&[t], boolean, &code).unwrap();
                assert_eq!((bounds.ticks, types), (2, vec![boolean]));
            }
            for bad in [
                Step::Binary(Rem, 0, 0),
                Step::Binary(BitOr, 0, 0),
                Step::Binary(BitAnd, 0, 0),
                Step::Binary(BitXor, 0, 0),
                Step::Binary(Shl, 0, 1),
                Step::Binary(Shr, 1, 0),
                Step::Binary(Add, 0, 1),
                Step::Binary(Div, 1, 0),
                Step::Not(0),
                Step::Cast(0, t),
                Step::Cast(1, t),
                Step::Cast(0, Ty::Value(Type::U32)),
                Step::Check(0),
                Step::Abort(0),
                call(Method::Write, vec![1]),
            ] {
                let code = [
                    Step::Param(0),
                    Step::Literal(Constant(1)),
                    bad,
                    Step::Return(0),
                ];
                assert!(
                    store.verify_with_types(&[t], t, &code).is_none(),
                    "{code:?}"
                );
            }
            let mixed = [
                Step::Param(0),
                Step::Param(1),
                Step::Binary(Add, 0, 1),
                Step::Return(2),
            ];
            assert!(
                store
                    .verify_with_types(&[Ty::Value(Type::F32), Ty::Value(Type::F64)], t, &mixed)
                    .is_none()
            );
        }
    }
}

fn definitions() -> Definitions {
    let record = |name: &str, ty| StructDef {
        name: name.into(),
        fields: vec![("x".into(), ty)],
    };
    Definitions::new(vec![
        TypeDef::Struct(record("Reading", Type::F64)),
        TypeDef::Enum(EnumDef {
            name: "Choice".into(),
            variants: vec![record("Narrow", Type::F32), record("Wide", Type::F64)],
        }),
        TypeDef::Struct(record("Wrapper", Type::Enum(1))),
        TypeDef::Struct(StructDef {
            name: "Link".into(),
            fields: vec![("next".into(), Type::NodeRef(3)), ("x".into(), Type::F32)],
        }),
    ])
}

#[test]
fn aggregates_allow_only_equality_and_float_keys_are_always_rejected() {
    let defs = definitions();
    assert_eq!(defs.comparison(Type::Struct(3)), Comparison::None);
    assert_eq!(defs.comparison(Type::Struct(2)), Comparison::Equality);
    for ty in [Type::F32, Type::F64, Type::Struct(0), Type::Enum(1)] {
        let t = Ty::Value(ty);
        assert_eq!(
            t.comparison(&defs),
            if ty.is_float() {
                Comparison::Partial
            } else {
                Comparison::Equality
            }
        );
        let word = Ty::Value(Type::U32);
        for v in [None, Some(word)] {
            let invalid = Kind::Tree(t, v, 4, 1);
            assert!(Store::new(defs.clone(), &[invalid], 4).is_none());
            assert!(store(defs.clone(), invalid).is_none());
        }
        assert!(store(defs.clone(), Kind::Tree(word, Some(t), 4, 1)).is_some());
        let list = store(defs.clone(), Kind::List(t)).unwrap();
        assert!(
            list.verify(
                Operation {
                    field: 0,
                    method: Method::Contains,
                    limit: Some(1)
                },
                &[t]
            )
            .is_some()
        );
        for (cmp, op) in COMPARISONS {
            let valid = ty.is_float() || matches!(cmp, CompareOp::Eq | CompareOp::Ne);
            let steps = [Step::Param(0), Step::Binary(op, 0, 0), Step::Return(1)];
            assert_eq!(
                list.verify_shared(&[t], Ty::Value(Type::Bool), &steps)
                    .is_some(),
                valid
            );
            if ty == Type::Enum(1) {
                let p = Program {
                    arguments: vec![Typed(ty)],
                    instructions: vec![
                        Let(0, Compare(cmp, Scalar(0), Scalar(0))),
                        Return(Register(0)),
                    ],
                }
                .verify_values(
                    FreeList,
                    Type::Bool,
                    Values {
                        definitions: defs.clone(),
                        ..Values::default()
                    },
                );
                assert_eq!(p.is_ok(), valid);
            }
        }
    }
}

#[test]
fn match_arm_register_reuse_keeps_distinct_arithmetic_widths() {
    let store = store(definitions(), Kind::List(Ty::Value(Type::Enum(1)))).unwrap();
    let steps = [
        Step::Param(0),
        Step::Match {
            subject: 0,
            id: 1,
            arms: (0..2)
                .map(|_| vec![Step::Neg(1), Step::Binary(Binary::Eq, 1, 2), Step::Yield(3)])
                .collect(),
            output: Some(Ty::Value(Type::Bool)),
        },
        Step::Return(1),
    ];
    let boolean = Ty::Value(Type::Bool);
    let (bounds, types) = store
        .verify_with_types(&[Ty::Value(Type::Enum(1))], boolean, &steps)
        .unwrap();
    assert_eq!(bounds.ticks, 5);
    assert_eq!(
        types,
        [Ty::Value(Type::F32), boolean, Ty::Value(Type::F64), boolean]
    );
}

#[test]
fn fixed_expansion_reads_all_words_before_restoring_and_encodes_before_writing() {
    for (ty, value, n) in WIDTHS {
        let program = |instructions| {
            Program {
                arguments: vec![Var(ty)],
                instructions,
            }
            .verify_typed(FreeList, ty)
        };
        let resolve = Resolve(0, Constant(0));
        let p = program(vec![
            Let(0, resolve),
            WriteNode { slot: 0, value },
            Let(1, resolve),
            ReadNode { slot: 1, dst: 2 },
            Return(Register(2)),
        ])
        .unwrap();
        let field = p.values().node_fields(ty).unwrap().next().unwrap();
        let mut encode = vec![Encode(field)];
        if n == 2 {
            encode.push(EncodeHigh(field));
        }
        encode.extend((0..n).map(WriteValue));
        let mut decode: Vec<_> = (0..n).map(ReadValue).collect();
        decode.push(Restore(field));
        assert_eq!(p.node_operation(1).unwrap().steps, encode);
        assert_eq!(p.node_operation(3).unwrap().steps, decode);
        assert_eq!(p.registers().len(), 3 + 2 * n);
        assert_eq!(p.longest_path(), 4 + 3 * n);
        assert_eq!(p.effects().read_bound() as usize, n);
        assert_eq!(p.effects().write_bound() as usize, n);
        for invalid in [
            Let(1, ReadAt(0)),
            WriteAt(0, Constant(1)),
            WriteNode {
                slot: 0,
                value: U64(1),
            },
        ] {
            assert!(program(vec![Let(0, resolve), invalid, Return(value)]).is_err());
        }
    }
}

#[test]
fn scalar_regions_have_no_raw_alias_or_nominal_id_collision() {
    let values = Values {
        definitions: definitions(),
        ..Values::default()
    };
    let verify = |arg: Argument, instructions| {
        Program {
            arguments: vec![arg],
            instructions,
        }
        .verify_values(FreeList, Type::U32, values.clone())
    };
    let mut hashes = HashSet::new();
    let done = Return(Constant(0));
    for arg in [
        Arena(2),
        Pool(2),
        SegmentedPool(1, 2, None),
        TypedArena(2, 0),
        TypedPool(2, 0),
        SegmentedPool(1, 2, Some(0)),
    ] {
        assert!(hashes.insert(verify(arg, vec![done]).unwrap().program_hash()));
    }
    for (ty, _, n) in WIDTHS {
        let id = ty.float_node_id().unwrap();
        assert_eq!(values.node_type(id), Some(ty));
        assert_eq!(values.node_cells(id), Some(n));
        assert!(values.width(Type::Struct(id)).is_none());
        assert!(values.width(Type::Enum(id)).is_none());
        for arg in [
            TypedArena(2, id),
            TypedPool(2, id),
            SegmentedPool(1, 2, Some(id)),
        ] {
            assert!(hashes.insert(verify(arg, vec![done]).unwrap().program_hash()));
            if arg.is_pool() {
                assert_eq!(arg.pool_layout(&values).unwrap().cells as usize, n);
            }
            for bad in [
                NodeValue(0, Register(0), Some(0)),
                Field(0, Register(0), None),
            ] {
                let e = verify(arg, vec![Let(0, Null(0)), Let(1, bad), done]).unwrap_err();
                assert_eq!((e.pc, e.reason), (Some(1), Error::InvalidArgument));
            }
        }
    }
    for id in [usize::MAX, u32::MAX as usize, u32::MAX as usize - 3] {
        for arg in [
            TypedArena(2, id),
            TypedPool(2, id),
            SegmentedPool(1, 2, Some(id)),
        ] {
            assert_eq!(
                verify(arg, vec![done]).unwrap_err().reason,
                Error::InvalidArgument
            );
        }
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

#[test]
fn fingerprints_preserve_raw_little_endian_literals_and_v1_control_flow() {
    let store = store(definitions(), Kind::List(Ty::Value(Type::Enum(1)))).unwrap();
    let prefix = format!(
        "effect-stm/shared/v1/{:?}/{:?}/{:?}/",
        &store.definitions()[..],
        store.fields(),
        store.layout()
    );
    let mut hashes = HashSet::new();
    for (value, tag, bytes) in [
        (F32Bits(0), 13, vec![0; 4]),
        (F32Bits(1 << 31), 13, vec![0, 0, 0, 128]),
        (F32Bits(0xff80_1234), 13, vec![0x34, 0x12, 0x80, 0xff]),
        (F32Bits(0xff80_1235), 13, vec![0x35, 0x12, 0x80, 0xff]),
        (F64Bits(0), 14, vec![0; 8]),
        (F64Bits(1 << 63), 14, vec![0, 0, 0, 0, 0, 0, 0, 128]),
        (
            F64Bits(0x7ff0_0000_0000_1234),
            14,
            vec![0x34, 0x12, 0, 0, 0, 0, 0xf0, 0x7f],
        ),
        (
            F64Bits(0x7ff0_0000_0000_1235),
            14,
            vec![0x35, 0x12, 0, 0, 0, 0, 0xf0, 0x7f],
        ),
    ] {
        let ty = value.literal_type().unwrap();
        let plain = Program {
            arguments: vec![],
            instructions: vec![Return(value)],
        }
        .verify_typed(FreeList, ty)
        .unwrap()
        .program_hash();
        let mut expected = vec![3, 0, tag, 9, tag + 1];
        expected.extend_from_slice(&bytes);
        expected.extend_from_slice(&[255, 0, 0, 0, 0]);
        assert_eq!(plain, fnv(&expected));
        assert!(hashes.insert(plain));

        let t = Ty::Value(ty);
        let code = [Step::Literal(value), Step::Return(0)];
        let hash = program_hash(&store, &[], t, &code);
        let mut expected = format!("{prefix}[]/{t:?}/[Literal({ty:?}Bits(").into_bytes();
        expected.extend_from_slice(&bytes);
        expected.extend_from_slice(b")), Return(0)]");
        assert_eq!(hash, fnv(&expected));
        assert!(hashes.insert(hash));

        let code = [
            Step::OrElse {
                left: vec![Step::Literal(value), Step::Yield(0)],
                right: vec![Step::Retry],
                output: Some(t),
            },
            Step::Return(0),
        ];
        store.verify_shared(&[], t, &code).unwrap();
        let mut expected =
            format!("{prefix}[]/{t:?}/[OrElse {{ left: [Literal({ty:?}Bits(").into_bytes();
        expected.extend_from_slice(&bytes);
        expected.extend_from_slice(
            format!(")), Yield(0)], right: [Retry], output: Some({t:?}) }}, Return(0)]").as_bytes(),
        );
        let hash = program_hash(&store, &[], t, &code);
        assert_eq!(hash, fnv(&expected));
        assert!(hashes.insert(hash));
    }
    let args = [Ty::Value(Type::Enum(1))];
    let output = Ty::Value(Type::U32);
    let code = [
        Step::Param(0),
        Step::Match {
            subject: 0,
            id: 1,
            arms: (0..2)
                .map(|_| {
                    vec![
                        Step::Literal(Bool(false)),
                        Step::If {
                            condition: 2,
                            body: vec![Step::Retry],
                        },
                        Step::Inline {
                            body: vec![Step::Literal(Constant(0)), Step::Return(4)],
                            output,
                        },
                        Step::Yield(4),
                    ]
                })
                .collect(),
            output: Some(output),
        },
        Step::Return(1),
    ];
    store.verify_shared(&args, output, &code).unwrap();
    let v1 = format!("{prefix}{args:?}/{output:?}/{code:?}");
    assert_eq!(
        program_hash(&store, &args, output, &code),
        fnv(v1.as_bytes())
    );
}
