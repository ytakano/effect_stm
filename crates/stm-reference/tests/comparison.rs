use stm_ir::{
    Definitions, EnumDef, StructDef, Type, TypeDef,
    containers::{Binary, Kind, Method, Operation, Step, Store, Ty},
};
use stm_reference::containers::{Failure, Model, Value};

const WORD: Ty = Ty::Value(Type::U32);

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
