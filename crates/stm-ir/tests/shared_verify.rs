use stm_ir::{
    Definitions, EnumDef, StructDef, Type, TypeDef, Value,
    containers::{
        Binary, Kind, Method, Operation, Shared,
        Step::{self, *},
        Store, Ty,
    },
};

const U: Ty = Ty::Value(Type::U32);
const W: Ty = Ty::Value(Type::U64);
const B: Ty = Ty::Value(Type::Bool);
const E: Ty = Ty::Value(Type::Enum(0));

fn store() -> Store {
    let defs = Definitions::new(vec![
        TypeDef::Enum(EnumDef {
            name: "Choice".into(),
            variants: vec![
                StructDef {
                    name: "Empty".into(),
                    fields: vec![],
                },
                StructDef {
                    name: "Number".into(),
                    fields: vec![("n".into(), Type::U32)],
                },
            ],
        }),
        TypeDef::Struct(StructDef {
            name: "Entry".into(),
            fields: vec![("flag".into(), Type::Bool), ("total".into(), Type::U64)],
        }),
    ]);
    let field = |t, n| Shared {
        kind: Kind::Value(t, n),
        capacity: n.unwrap_or(1),
        initial: None,
    };
    Store::shared(
        defs,
        &[
            field(U, Some(3)),
            field(U, Some(3)),
            field(W, None),
            field(U, None),
        ],
    )
    .unwrap()
}

fn lit(i: u32) -> Step {
    Literal(Value::Constant(i))
}
fn index(field: usize, index: usize) -> Step {
    Index { field, index }
}
fn call(field: usize, method: Method, args: &[usize]) -> Step {
    Call(
        Operation {
            field,
            method,
            limit: None,
        },
        args.to_vec(),
    )
}

#[test]
fn each_array_access_consumes_its_own_field_specific_index() {
    let s = store();
    let read = |field, id| call(field, Method::Read, &[id]);
    let valid = |code: &[Step]| s.verify_shared(&[U], U, code).is_some();
    assert!(valid(&[
        Param(0),
        index(0, 0),
        index(1, 0),
        read(1, 2),
        call(0, Method::Write, &[1, 3]),
        Return(3)
    ]));
    assert!(!valid(&[Param(0), read(0, 0), Return(1)]));
    assert!(!valid(&[Param(0), index(0, 0), read(1, 1), Return(2)]));
    assert!(!valid(&[
        Param(0),
        index(0, 0),
        read(0, 1),
        read(0, 1),
        Return(3)
    ]));
    assert!(!valid(&[Param(0), index(0, 0), read(0, 1), Return(1)]));
    assert!(!valid(&[
        Param(0),
        index(0, 0),
        index(1, 0),
        read(0, 1),
        read(1, 2),
        Return(4)
    ]));
    assert!(!valid(&[Param(0), index(3, 0), Return(0)]));
    assert!(!valid(&[Param(0), index(0, 0), Return(0)]));
    assert!(!valid(&[
        Param(0),
        index(0, 0),
        Inline {
            body: vec![read(0, 1), Return(2)],
            output: U
        },
        Return(2)
    ]));
}

#[test]
fn constant_indices_fold_checked_arithmetic_and_casts_without_replacing_faults() {
    let s = store();
    let program = |a, b| {
        [
            Literal(Value::I64(a)),
            Literal(Value::I64(b)),
            Step::Binary(Binary::Add, 0, 1),
            Cast(2, U),
            index(1, 3),
            call(1, Method::Read, &[4]),
            Return(5),
        ]
    };
    assert!(s.verify_shared(&[], U, &program(-1, 3)).is_some());
    assert!(s.verify_shared(&[], U, &program(-1, 4)).is_none());
    assert!(s.verify_shared(&[], U, &program(i64::MAX, 1)).is_some());
    assert!(s.verify_shared(&[], U, &program(-3, 1)).is_some());
}

#[test]
fn early_returns_and_yielding_arms_have_distinct_successors() {
    let s = store();
    let branch = [
        Param(0),
        If {
            condition: 0,
            body: vec![call(2, Method::Read, &[]), Return(1)],
        },
        Literal(Value::U64(77)),
        call(2, Method::Write, &[2]),
        Return(2),
    ];
    let b = s.verify_shared(&[B], W, &branch).unwrap();
    assert_eq!((b.reads, b.writes, b.ticks, b.temp_words), (2, 2, 6, 71));
    let arms = vec![
        vec![call(3, Method::Read, &[]), Yield(1)],
        vec![call(3, Method::Write, &[1]), Return(1)],
    ];
    let code = [
        Param(0),
        Match {
            subject: 0,
            id: 0,
            arms,
            output: Some(U),
        },
        call(3, Method::Read, &[]),
        Return(1),
    ];
    let b = s.verify_shared(&[E], U, &code).unwrap();
    assert_eq!((b.reads, b.writes, b.ticks, b.temp_words), (2, 1, 7, 6));
    let body = vec![
        If {
            condition: 0,
            body: vec![lit(8), Return(1)],
        },
        lit(11),
        Return(2),
    ];
    let code = [
        Param(0),
        Inline { body, output: U },
        call(3, Method::Write, &[1]),
        Return(1),
    ];
    let b = s.verify_shared(&[B], U, &code).unwrap();
    assert_eq!((b.reads, b.writes, b.ticks, b.temp_words), (0, 1, 7, 5));
}

#[test]
fn unreachable_steps_scope_leaks_and_ill_typed_returns_are_rejected() {
    let s = store();
    let inline = |body| Inline { body, output: U };
    let bad = |code: &[Step]| assert!(s.verify_shared(&[B], U, code).is_none(), "{code:?}");
    bad(&[]);
    bad(&[Param(0), lit(0)]);
    bad(&[Param(0), Retry, lit(0), Return(2)]);
    bad(&[Param(0), Return(usize::MAX)]);
    bad(&[Param(0), Yield(0)]);
    bad(&[Param(0), Param(0), Retry]);
    bad(&[Param(0), inline(vec![Return(0)]), Return(1)]);
    bad(&[Param(0), inline(vec![lit(0)]), Return(1)]);
    bad(&[Param(0), inline(vec![lit(1), lit(2), Return(1)]), Return(2)]);
    bad(&[
        Param(0),
        If {
            condition: 0,
            body: vec![lit(1)],
        },
        Return(1),
    ]);
    bad(&[
        Param(0),
        If {
            condition: 0,
            body: vec![Return(0)],
        },
        lit(1),
        Return(2),
    ]);
    bad(&[
        Param(0),
        If {
            condition: 0,
            body: vec![Yield(0)],
        },
        Retry,
    ]);
    bad(&[
        Param(0),
        lit(1),
        If {
            condition: 1,
            body: vec![],
        },
        Retry,
    ]);
    bad(&[Param(0), lit(1), call(2, Method::Write, &[1]), Return(1)]);
}

#[test]
fn matches_verify_all_arms_payload_types_and_result_join() {
    let s = store();
    let check = |arms, output| {
        let mut code = vec![
            Param(0),
            Match {
                subject: 0,
                id: 0,
                arms,
                output,
            },
        ];
        if output.is_some() {
            code.push(Return(1));
        }
        s.verify_shared(&[E], U, &code).is_some()
    };
    assert!(check(vec![vec![Retry], vec![Return(1)]], None));
    assert!(!check(vec![vec![Retry]], None));
    assert!(!check(vec![vec![Return(1)], vec![Retry]], None));
    assert!(!check(vec![vec![Retry], vec![Yield(1)]], None));
    assert!(!check(vec![vec![Retry], vec![Return(1)]], Some(U)));
    assert!(!check(vec![vec![Retry], vec![Yield(0)]], Some(U)));
    assert!(!check(vec![vec![lit(2)], vec![Yield(1)]], Some(U)));
}

#[test]
fn constructors_numeric_operations_and_projections_are_nominally_typed() {
    let s = store();
    let entry = Ty::Value(Type::Struct(1));
    let construct = |ty, tag, fields| Construct { ty, tag, fields };
    let verify = |op| s.verify_shared(&[B, W], U, &[Param(0), Param(1), op, lit(2), Return(3)]);
    let code = [
        Param(0),
        Param(1),
        construct(entry, 0, vec![0, 1]),
        Project(2, "total".into()),
        Return(3),
    ];
    assert!(s.verify_shared(&[B, W], W, &code).is_some());
    for op in [
        construct(entry, 0, vec![1, 0]),
        construct(entry, 1, vec![0, 1]),
        construct(E, 2, vec![]),
        construct(E, 1, vec![0]),
        Project(1, "total".into()),
        Cast(0, U),
        Cast(1, B),
        Neg(1),
        Step::Binary(Binary::Shl, 1, 1),
        Step::Binary(Binary::Add, 0, 0),
        Abort(0),
        Literal(Value::Register(1)),
    ] {
        assert!(verify(op).is_none());
    }
}

#[test]
fn limits_count_all_blocks_and_separate_arguments_literals_and_computed_results() {
    let s = store();
    let params = |types: &[Ty]| {
        let mut code = (0..types.len()).map(Param).collect::<Vec<_>>();
        code.push(Retry);
        s.verify_shared(types, U, &code).is_some()
    };
    assert!(params(&[E; 8]));
    assert!(!params(&[E; 9]));
    assert!(!params(&[Ty::Value(Type::Slot(0))]));
    assert!(!params(&[Ty::Unit]));
    let mut code = vec![Param(0)];
    code.extend((0..64).map(Not));
    code.extend((0..190).map(lit));
    code.push(Return(64));
    assert!(s.verify_shared(&[U], U, &code).is_some());
    code[65] = Not(64);
    assert!(s.verify_shared(&[U], U, &code).is_none());
    code[65] = If {
        condition: 0,
        body: vec![Retry],
    };
    assert!(s.verify_shared(&[B], B, &code).is_none());
    let mut nested = vec![Retry];
    for _ in 0..32 {
        nested = vec![If {
            condition: 0,
            body: nested,
        }];
    }
    let mut code = vec![Param(0)];
    code.extend(nested);
    code.push(Retry);
    assert!(s.verify_shared(&[B], U, &code).is_none());
}

#[test]
fn hosted_begin_and_overflow_are_accounted_for_even_on_failure() {
    let s = Store::shared(
        Definitions::default(),
        &[Shared {
            kind: Kind::List(U),
            // Each individual scan fits the store and u32 budget. Two
            // such scans overflow without exceeding the declared length.
            capacity: u32::MAX / 10,
            initial: Some(0),
        }],
    )
    .unwrap();
    let start = s.verify_shared(&[], U, &[Retry]).unwrap();
    assert_eq!((start.reads, start.writes, start.ticks), (1, 0, 1));
    let scan = || {
        Call(
            Operation {
                field: 0,
                method: Method::Contains,
                limit: Some(u32::MAX / 10),
            },
            vec![0],
        )
    };
    assert!(
        s.verify_shared(&[U], U, &[Param(0), scan(), Retry])
            .is_some()
    );
    assert!(
        s.verify_shared(&[U], U, &[Param(0), scan(), scan(), Retry])
            .is_none()
    );
    for limit in [2, 32768] {
        let repeated = Repeat {
            count: 0,
            limit,
            body: vec![scan()],
        };
        assert!(
            s.verify_shared(&[U], U, &[Param(0), repeated, Return(0)])
                .is_none()
        );
    }
    let choice = |exit| {
        let branches = OrElse {
            left: vec![scan(), exit],
            right: vec![scan(), Yield(1)],
            output: Some(B),
        };
        s.verify_shared(&[U], B, &[Param(0), branches, Return(1)])
    };
    assert!(choice(Retry).is_none());
    assert!(choice(Yield(1)).is_some());
}

#[test]
fn folding_observes_the_actual_integer_width_and_signedness() {
    use stm_ir::containers::ConstantValue::{self, Integer};
    let binary = |op, ty, a, b| {
        ConstantValue::infer(
            &Step::Binary(op, 0, 1),
            &Definitions::default(),
            &[ty, ty],
            &[Integer(a), Integer(b)],
        )
        .integer()
    };
    let signed = Ty::Value(Type::I32);
    assert_eq!(binary(Binary::Rem, signed, i128::from(i32::MIN), -1), None);
    assert_eq!(binary(Binary::Div, signed, i128::from(i32::MIN), -1), None);
    assert_eq!(binary(Binary::Shl, U, 1 << 31, 1), Some(0));
    assert_eq!(binary(Binary::Shl, U, 1, 32), None);
    assert_eq!(binary(Binary::Shr, signed, -2, 1), Some(-1));
    assert_eq!(binary(Binary::Add, W, i128::from(u64::MAX), 1), None);
    assert_eq!(
        ConstantValue::infer(
            &Cast(0, U),
            &Definitions::default(),
            &[signed],
            &[Integer(-1)]
        )
        .integer(),
        None
    );
}

#[test]
fn aborting_a_helper_skips_the_callers_remaining_reads() {
    let s = store();
    let failing = || vec![call(2, Method::Read, &[]), Retry];
    for body in [
        failing(),
        vec![
            If {
                condition: 0,
                body: failing(),
            },
            lit(9),
            Return(2),
        ],
    ] {
        let code = [
            Param(0),
            Inline { body, output: U },
            call(3, Method::Read, &[]),
            Return(2),
        ];
        let b = s.verify_shared(&[B], U, &code).unwrap();
        assert_eq!(b.reads, 2);
    }
}

#[test]
fn small_integer_operations_preserve_width_and_require_u32_shift_counts() {
    let s = store();
    let inputs = [
        Value::U8(1),
        Value::I8(1),
        Value::U16(1),
        Value::I16(1),
        Value::Constant(1),
    ];
    for a in inputs {
        let ty = Ty::Value(a.literal_type().unwrap());
        for b in inputs {
            let valid = |op| {
                s.verify_shared(
                    &[],
                    ty,
                    &[Literal(a), Literal(b), Step::Binary(op, 0, 1), Return(2)],
                )
                .is_some()
            };
            assert_eq!(valid(Binary::Add), a == b);
            assert_eq!(valid(Binary::Shl), b == Value::Constant(1));
        }
        let neg = [Literal(a), Neg(0), Return(1)];
        assert_eq!(
            s.verify_shared(&[], ty, &neg).is_some(),
            matches!(a, Value::I8(_) | Value::I16(_))
        );
    }
    let valid = |n| {
        s.verify_shared(
            &[],
            U,
            &[
                Literal(Value::U8(n)),
                lit(1),
                Step::Binary(Binary::Shl, 0, 1),
                Cast(2, U),
                index(1, 3),
                call(1, Method::Read, &[4]),
                Return(5),
            ],
        )
        .is_some()
    };
    assert!(valid(128));
    assert!(!valid(130));
}

#[test]
fn retained_loops_confine_the_index_and_reject_invalid_operands() {
    let s = store();
    let repeat = |limit, body| Repeat {
        count: 0,
        limit,
        body,
    };
    let verify = |ty, step, output| s.verify_shared(&[ty], U, &[Param(0), step, Return(output)]);
    let copy = || vec![index(0, 1), call(0, Method::Write, &[2, 1])];
    let cost = verify(U, repeat(3, copy()), 0).unwrap();
    assert_eq!((cost.reads, cost.writes, cost.ticks), (0, 3, 14));
    assert_eq!(
        cost.temp_words,
        verify(U, repeat(1, copy()), 0).unwrap().temp_words
    );
    assert!(verify(U, repeat(0, copy()), 0).is_none());
    assert!(verify(U, repeat(32769, copy()), 0).is_none());
    assert!(verify(B, repeat(1, copy()), 0).is_none());
    assert!(verify(U, repeat(3, copy()), 1).is_none());
    assert!(verify(U, repeat(3, copy()), 2).is_none());
    assert!(verify(U, repeat(3, vec![Return(1)]), 0).is_none());
    // In a nested loop the inner index occupies slot 2, so the array
    // call cannot use it as an already checked address.
    assert!(verify(U, repeat(3, vec![repeat(1, copy())]), 0).is_none());
    assert!(verify(U, repeat(3, vec![repeat(1, vec![repeat(1, vec![])])]), 0).is_none());
    assert!(verify(U, repeat(3, vec![index(0, 1)]), 0).is_none());
    assert!(verify(U, repeat(3, vec![index(0, 2)]), 0).is_none());
}

#[test]
fn repeated_carries_verify_the_initial_value_back_edge_and_break_target() {
    let s = store();
    let carry = |initial, next, body| RepeatCarry {
        count: 0,
        limit: 3,
        initial,
        next,
        body,
    };
    let verify =
        |step, result| s.verify_shared(&[U, B], U, &[Param(0), Param(1), step, Return(result)]);
    // Outer carry and index are 2,3. Inner carry and index are 4,5.
    let nested = |limit| {
        carry(
            0,
            4,
            vec![RepeatCarry {
                count: 2,
                limit,
                initial: 3,
                next: 7,
                body: vec![
                    BreakIf(1),
                    call(3, Method::Read, &[]),
                    call(3, Method::Write, &[7]),
                ],
            }],
        )
    };
    let bound = verify(nested(2), 2).unwrap();
    assert_eq!((bound.ticks, bound.reads, bound.writes), (44, 6, 6));
    assert_eq!(
        bound.temp_words,
        verify(nested(32768), 2).unwrap().temp_words
    );
    for invalid in [
        BreakIf(1),
        carry(1, 2, vec![]),
        carry(2, 2, vec![]),
        carry(0, 1, vec![]),
        carry(0, usize::MAX, vec![]),
        carry(0, 4, vec![BreakIf(1)]),
        carry(0, 4, vec![index(0, 3), call(0, Method::Read, &[4])]),
        carry(0, 2, vec![BreakIf(2)]),
        carry(0, 2, vec![BreakIf(4)]),
        carry(
            0,
            2,
            vec![Inline {
                body: vec![BreakIf(1), Return(2)],
                output: U,
            }],
        ),
        carry(
            0,
            2,
            vec![OrElse {
                left: vec![BreakIf(1), Yield(2)],
                right: vec![Retry],
                output: Some(U),
            }],
        ),
        carry(0, 2, vec![nested(2)]),
    ] {
        assert!(verify(invalid, 0).is_none());
    }
    for leaked in 3..=7 {
        assert!(verify(nested(1), leaked).is_none());
    }
}

#[test]
fn a_break_reaches_the_suffix_even_if_the_back_edge_is_unreachable() {
    let code = [
        Param(0),
        Param(1),
        RepeatCarry {
            count: 0,
            limit: 32768,
            initial: 0,
            next: 6,
            body: vec![
                call(3, Method::Write, &[2]),
                BreakIf(1),
                Inline {
                    body: vec![Retry],
                    output: U,
                },
            ],
        },
        call(3, Method::Write, &[2]),
        Return(2),
    ];
    let cost = store().verify_shared(&[U, B], U, &code).unwrap();
    assert_eq!((cost.ticks, cost.writes), (8, 2));
}

#[test]
fn conditional_break_charges_its_prefix_once_and_skips_the_iteration_suffix() {
    let s = store();
    let condition = |body| If { condition: 1, body };
    let repeat = |body| Repeat {
        count: 0,
        limit: 3,
        body,
    };
    let verify = |step| s.verify_shared(&[U, B], U, &[Param(0), Param(1), step, Return(0)]);
    let branch = || condition(vec![call(2, Method::Read, &[]), Break]);
    let loop_body = vec![branch(), call(3, Method::Write, &[0])];
    let bound = verify(repeat(loop_body)).unwrap();
    // Two normal iterations (index, if, write), then index, if, read, break.
    assert_eq!(
        (bound.ticks, bound.reads, bound.writes),
        (1 + 2 * 4 + 6 + 1, 2, 3)
    );
    let nested = verify(repeat(vec![repeat(vec![branch()])])).unwrap();
    assert_eq!(nested.reads, 6);
    for invalid in [
        Break,
        branch(),
        repeat(vec![Break]),
        repeat(vec![condition(vec![Break, lit(1)])]),
        repeat(vec![Inline {
            body: vec![branch(), Return(0)],
            output: U,
        }]),
        repeat(vec![OrElse {
            left: vec![branch(), Yield(0)],
            right: vec![Retry],
            output: Some(U),
        }]),
    ] {
        assert!(verify(invalid).is_none());
    }
}
