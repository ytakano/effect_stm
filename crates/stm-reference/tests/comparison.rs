use stm_ir::{
    Definitions, EnumDef, StructDef, Type, TypeDef,
    containers::{Binary, Kind, Method, Operation, Step, Store, Ty},
};
use stm_reference::containers::{Failure, Model, Value};

const WORD: Ty = Ty::Value(Type::U32);

#[test]
fn float_comparisons_are_partial_and_preserve_operand_bits() {
    use Binary::*;
    use Step::{Param, Return};
    use Value::{Bool, F32Bits, F64Bits};
    let store = Store::new(Definitions::default(), &[Kind::Var], 0).unwrap();
    let mut model = Model::new(&store);
    for (ty, nan, zero, negative_zero, one) in [
        (
            Type::F32,
            F32Bits(0xff80_1234),
            F32Bits(0),
            F32Bits(1 << 31),
            F32Bits(0x3f80_0000),
        ),
        (
            Type::F64,
            F64Bits(0x7ff8_0000_0000_0001),
            F64Bits(0),
            F64Bits(1 << 63),
            F64Bits(0x3ff0_0000_0000_0000),
        ),
    ] {
        let signature = [Ty::Value(ty); 2];
        let unordered = [false, true, false, false, false, false];
        for (a, b, results) in [
            (&nan, &nan, unordered),
            (&nan, &one, unordered),
            (&one, &nan, unordered),
            (
                &zero,
                &negative_zero,
                [true, false, false, true, false, true],
            ),
            (
                &negative_zero,
                &one,
                [false, true, true, true, false, false],
            ),
        ] {
            let inputs = [a.clone(), b.clone()];
            for (op, expected) in [Eq, Ne, Lt, Le, Gt, Ge].into_iter().zip(results) {
                let mut code = [Param(0), Param(1), Step::Binary(op, 0, 1), Return(2)];
                assert_eq!(model.run(&signature, &code, &inputs), Ok(Bool(expected)));
                code[3] = Return(0);
                assert_eq!(model.run(&signature, &code, &inputs), Ok(a.clone()));
            }
        }
        let code = [Param(0), Param(1), Step::Binary(Rem, 0, 1), Return(2)];
        assert_eq!(
            model.run(&signature, &code, &[one, zero]),
            Err(Failure::Invalid)
        );
    }
}

#[test]
fn list_membership_compares_active_float_fields_as_values() {
    use Step::{Param, Return};
    use Value::{Bool, F64Bits};
    let defs = Definitions::new(vec![TypeDef::Enum(EnumDef {
        name: "Sample".into(),
        variants: ["First", "Second"]
            .map(|name| StructDef {
                name: name.into(),
                fields: vec![("x".into(), Type::F64)],
            })
            .into(),
    })]);
    let ty = Ty::Value(Type::Enum(0));
    let store = Store::new(defs, &[Kind::List(ty)], 1).unwrap();
    let call = |method, arg, limit| {
        Step::Call(
            Operation {
                field: 0,
                method,
                limit,
            },
            vec![arg],
        )
    };
    let sample = |tag, bits| Value::Enum {
        id: 0,
        tag,
        fields: vec![F64Bits(bits)],
    };
    let nan = sample(0, 0x7ff0_0000_0000_1234);
    for (a, b, same) in [
        (sample(0, 0), sample(0, 1 << 63), true),
        (sample(0, 0), sample(1, 0), false),
        (nan.clone(), nan, false),
    ] {
        let mut model = Model::new(&store);
        let inputs = [a, b];
        let code = [
            Param(0),
            Param(1),
            call(Method::PushBack, 0, None),
            call(Method::Contains, 1, Some(1)),
            Return(3),
        ];
        assert_eq!(model.run(&[ty; 2], &code, &inputs), Ok(Bool(same)));
        for (op, result) in [
            (Binary::Eq, Ok(Bool(same))),
            (Binary::Ne, Ok(Bool(!same))),
            (Binary::Lt, Err(Failure::Invalid)),
        ] {
            let code = [Param(0), Param(1), Step::Binary(op, 0, 1), Return(2)];
            assert_eq!(model.run(&[ty; 2], &code, &inputs), result);
        }
    }
}

// The positions in the supplied sequence are the independent order oracle.
// Checking all pairs against this order covers every triple transitively.
fn check_order(defs: Definitions, ty: Ty, ordered: &[Value]) {
    use Binary::*;
    use Method::*;
    use Step::{Param, Return};
    use Value::{Bool, U32};
    let schema = Store::new(
        defs,
        &[Kind::Tree(ty, Some(WORD), 4, 4), Kind::Tree(ty, None, 4, 4)],
        32,
    )
    .unwrap();
    let mut model = Model::new(&schema).with_symbols((7 << 32) | 8);
    for (i, a) in ordered.iter().enumerate() {
        for (j, b) in ordered.iter().enumerate() {
            for (op, expected) in [
                (Eq, i == j),
                (Ne, i != j),
                (Lt, i < j),
                (Le, i <= j),
                (Gt, i > j),
                (Ge, i >= j),
            ] {
                let code = [Param(0), Param(1), Step::Binary(op, 0, 1), Return(2)];
                assert_eq!(
                    model.run(&[ty, ty], &code, &[a.clone(), b.clone()]),
                    Ok(Bool(expected)),
                    "{a:?} {op:?} {b:?}"
                );
            }
        }
    }
    for field in [0, 1] {
        let mut call = |method, types: &[Ty], inputs: &[Value]| {
            let n = types.len();
            let mut code = (0..n).map(Param).collect::<Vec<_>>();
            let limit = matches!(method, At | Range | RangeAt).then_some(16);
            code.push(Step::Call(
                Operation {
                    field,
                    method,
                    limit,
                },
                (0..n).collect(),
            ));
            code.push(Return(n));
            model.run(types, &code, inputs)
        };
        for fresh in [true, false] {
            for key in ordered.iter().rev() {
                let result = if field == 0 {
                    call(Insert, &[ty, WORD], &[key.clone(), U32(u32::from(!fresh))])
                } else {
                    call(Insert, &[ty], std::slice::from_ref(key))
                };
                assert_eq!(result, Ok(Bool(fresh)));
            }
            assert_eq!(call(Len, &[], &[]), Ok(U32(ordered.len() as u32)));
        }
        for (i, key) in ordered.iter().enumerate() {
            assert_eq!(call(At, &[WORD], &[U32(i as u32)]), Ok(key.clone()));
            assert_eq!(
                call(Contains, &[ty], std::slice::from_ref(key)),
                Ok(Bool(true))
            );
            if field == 0 {
                assert_eq!(call(Get, &[ty], std::slice::from_ref(key)), Ok(U32(1)));
            }
            for (j, hi) in ordered.iter().enumerate() {
                let count = j.saturating_sub(i);
                assert_eq!(
                    call(Range, &[ty, ty], &[key.clone(), hi.clone()]),
                    Ok(U32(count as u32))
                );
                for k in 0..=count {
                    let expected = if k < count {
                        Ok(ordered[i + k].clone())
                    } else {
                        Err(Failure::Missing)
                    };
                    assert_eq!(
                        call(
                            RangeAt,
                            &[ty, ty, WORD],
                            &[key.clone(), hi.clone(), U32(k as u32)]
                        ),
                        expected
                    );
                }
            }
        }
        for key in ordered {
            let value = if field == 0 { U32(1) } else { Value::Unit };
            assert_eq!(call(Remove, &[ty], std::slice::from_ref(key)), Ok(value));
            assert_eq!(
                call(Contains, &[ty], std::slice::from_ref(key)),
                Ok(Bool(false))
            );
        }
    }
    assert_eq!(model.used_nodes(), 0);
}

#[test]
fn scalar_and_string_orders() {
    macro_rules! check {
        ($variant:ident, $values:expr) => {
            check_order(
                Definitions::default(),
                Ty::Value(Type::$variant),
                &$values.map(Value::$variant),
            )
        };
    }
    check!(Bool, [false, true]);
    check!(U8, [0, 127, 128, u8::MAX]);
    check!(I8, [i8::MIN, -1, 0, 1, i8::MAX]);
    check!(U16, [0, 255, 256, 32768, u16::MAX]);
    check!(I16, [i16::MIN, -1, 0, 1, i16::MAX]);
    check!(U32, [0, 1, 1 << 31, u32::MAX]);
    check!(I32, [i32::MIN, -1, 0, 1, i32::MAX]);
    check!(U64, [0, u32::MAX as u64, 1 << 32, 1 << 63, u64::MAX]);
    check!(I64, [i64::MIN, -(1 << 32), -1, 0, 1 << 32, i64::MAX]);
    check_order(
        Definitions::default(),
        Ty::SymbolId,
        &[0, 1, 2, 3, 7].map(|i| Value::SymbolId(7, i)),
    );
    check_order(
        Definitions::default(),
        Ty::FixedStr(8),
        &["", "a", "a\0", "aa", "e\u{301}", "é", "木"].map(|s| Value::FixedStr(s.into())),
    );
}

#[test]
fn aggregate_orders_use_declarations_and_only_active_fields() {
    let record = |name: &str| StructDef {
        name: name.into(),
        fields: vec![("z".into(), Type::I64), ("a".into(), Type::Bool)],
    };
    let defs = Definitions::new(vec![
        TypeDef::Struct(record("Pair")),
        TypeDef::Enum(EnumDef {
            name: "Choice".into(),
            variants: vec![
                record("Z"),
                StructDef {
                    name: "A".into(),
                    fields: vec![],
                },
            ],
        }),
    ]);
    let fields = [
        (-1, true),
        (0, false),
        (0, true),
        (1, false),
        (1 << 32, true),
    ]
    .map(|(n, b)| vec![Value::I64(n), Value::Bool(b)]);
    check_order(
        defs.clone(),
        Ty::Value(Type::Struct(0)),
        &fields.clone().map(|fields| Value::Struct { id: 0, fields }),
    );
    let mut variants = fields
        .into_iter()
        .map(|fields| Value::Enum {
            id: 1,
            tag: 0,
            fields,
        })
        .collect::<Vec<_>>();
    variants.push(Value::Enum {
        id: 1,
        tag: 1,
        fields: vec![],
    });
    check_order(defs, Ty::Value(Type::Enum(1)), &variants);
}
