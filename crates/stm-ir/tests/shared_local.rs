use stm_ir::{
    Definitions, Type, Value,
    containers::{Kind, Local, LocalMethod, Shared, Step, Store, Ty},
};

const WORD: Ty = Ty::Value(Type::U32);

fn decl() -> Step {
    Step::LocalDecl(vec![Local::Queue(1), Local::BitSet(1)])
}

fn op(local: usize, method: LocalMethod, operand: Option<usize>) -> Step {
    Step::LocalOp {
        local,
        method,
        operand,
    }
}

#[test]
fn verifier_rechecks_the_declaration_prefix_methods_and_visibility() {
    let store = Store::shared(
        Definitions::default(),
        &[Shared {
            kind: Kind::Value(WORD, None),
            capacity: 1,
            initial: None,
        }],
    )
    .unwrap();
    let explicit = Store::new(Definitions::default(), &[Kind::Var], 0).unwrap();
    let len = || op(0, LocalMethod::Len, None);
    let literal = || Step::Literal(Value::Constant(1));
    let valid = [decl(), len(), Step::Return(1)];
    let checked = store.verify_for_emission(&[], WORD, &valid).unwrap();
    assert_eq!(checked.local_words, 4);
    assert_eq!(checked.bounds.ticks, 6);
    assert_eq!((checked.bounds.reads, checked.bounds.writes), (0, 0));
    assert!(explicit.verify_for_emission(&[], WORD, &valid).is_none());

    for mut code in [
        vec![len()],
        vec![decl(), decl()],
        vec![Step::LocalDecl(vec![])],
        vec![Step::LocalDecl(vec![Local::Queue(0)])],
        vec![Step::LocalDecl(vec![Local::BitSet(0)])],
        vec![Step::LocalDecl(vec![Local::Stack(0)])],
        vec![Step::LocalDecl(vec![Local::Vec(0)])],
        vec![Step::LocalDecl(vec![Local::Array(0)])],
        vec![Step::LocalDecl(vec![Local::Stack(u32::MAX)])],
        vec![
            Step::LocalDecl(vec![Local::Stack(1)]),
            literal(),
            Step::LocalSet {
                local: 0,
                index: 1,
                value: 1,
            },
        ],
        vec![
            Step::LocalDecl(vec![Local::Vec(1)]),
            literal(),
            Step::LocalSet {
                local: 1,
                index: 1,
                value: 1,
            },
        ],
        vec![
            Step::LocalDecl(vec![Local::Array(1)]),
            literal(),
            Step::LocalSet {
                local: 0,
                index: 0,
                value: 1,
            },
        ],
        vec![
            Step::LocalDecl(vec![Local::Array(1)]),
            literal(),
            Step::LocalSet {
                local: 0,
                index: 1,
                value: 2,
            },
        ],
        vec![Step::LocalDecl(vec![Local::Queue(u32::MAX)])],
        vec![Step::LocalDecl(vec![Local::Queue(33000); 2])],
        vec![Step::LocalDecl(vec![Local::BitSet(1); 33])],
        vec![literal(), decl()],
        vec![decl(), op(2, LocalMethod::Len, None)],
        vec![decl(), op(1, LocalMethod::Len, None)],
        vec![decl(), op(1, LocalMethod::Insert, None)],
        vec![decl(), op(0, LocalMethod::PushBack, Some(0))],
        vec![decl(), op(0, LocalMethod::PushBack, Some(999))],
        vec![decl(), literal(), op(0, LocalMethod::Clear, Some(1))],
        vec![
            decl(),
            Step::Literal(Value::Bool(true)),
            op(1, LocalMethod::Remove, Some(1)),
        ],
        vec![
            decl(),
            Step::Inline {
                body: vec![len(), Step::Return(1)],
                output: WORD,
            },
        ],
        vec![Step::Inline {
            body: vec![decl(), len(), Step::Return(1)],
            output: WORD,
        }],
        vec![
            decl(),
            Step::OrElse {
                left: vec![Step::Retry],
                right: vec![literal(), Step::Yield(1)],
                output: Some(WORD),
            },
        ],
    ] {
        code.push(literal());
        code.push(Step::Return(code.len() - 1));
        assert!(store.verify_shared(&[], WORD, &code).is_none(), "{code:?}");
    }
}

fn value_store() -> Store {
    Store::shared(
        vec![stm_ir::StructDef {
            name: "Totals".into(),
            fields: vec![("left".into(), Type::U64), ("right".into(), Type::U64)],
        }]
        .into(),
        &[Shared {
            kind: Kind::Value(WORD, Some(4)),
            capacity: 4,
            initial: None,
        }],
    )
    .unwrap()
}

fn init(local: usize, ty: Ty, value: usize) -> Step {
    Step::LocalInit { local, ty, value }
}

fn read(local: usize, field: Option<usize>) -> Step {
    Step::LocalRead { local, field }
}

fn write(local: usize, field: Option<usize>, value: usize) -> Step {
    Step::LocalWrite {
        local,
        field,
        value,
    }
}

#[test]
fn transfers_charge_only_the_selected_width_and_keep_the_scratch_layout() {
    use stm_ir::containers::program_hash;

    let store = value_store();
    let pair = Ty::Value(Type::Struct(0));
    let program = |field| {
        [
            Step::Param(0),
            Step::LocalDecl(vec![Local::BitSet(1); 32]),
            init(0, pair, 0),
            read(0, Some(0)),
            write(0, Some(field), 3),
            read(0, None),
            write(0, None, 5),
            Step::Return(5),
        ]
    };
    let code = program(1);
    let checked = store.verify_for_emission(&[pair], pair, &code).unwrap();
    assert_eq!(checked.local_words, 32);
    let b = checked.bounds;
    assert_eq!((b.reads, b.writes), (0, 0));
    assert_eq!(b.ticks, 32 + 3 + 1 + 1 + 3 + 3 + 1);
    assert_eq!(b.temp_words, 32 * 6 + 4 + 4 + 2 + 4);
    let hash = |field| program_hash(&store, &[pair], pair, &program(field));
    assert_ne!(hash(1), hash(0));
    assert_eq!(hash(1), program_hash(&store, &[pair], pair, &code));
}

#[test]
fn mutable_values_require_a_unique_pure_initializer_in_their_own_function() {
    use stm_ir::containers::{Method, Operation};
    let store = value_store();
    let shared_read = || {
        Step::Call(
            Operation {
                field: 0,
                method: Method::Read,
                limit: None,
            },
            vec![1],
        )
    };
    let index = || Step::Index { field: 0, index: 0 };
    let first = || init(0, WORD, 0);
    let literal = || Step::Literal(Value::Constant(1));
    for body in [
        vec![read(0, None)],
        vec![write(0, None, 0)],
        vec![first(), first()],
        vec![init(1, WORD, 0)],
        vec![init(0, WORD, 1)],
        vec![init(0, Ty::Value(Type::U64), 0)],
        vec![first(), read(1, None)],
        vec![first(), read(0, Some(0))],
        vec![first(), write(0, Some(0), 0)],
        vec![first(), Step::Literal(Value::U64(0)), write(0, None, 2)],
        vec![first(), read(0, None), init(1, WORD, 2)],
        vec![index(), shared_read(), init(0, WORD, 2)],
        vec![
            first(),
            Step::Index { field: 0, index: 0 },
            write(0, None, 2),
            Step::Call(
                Operation {
                    field: 0,
                    method: Method::Read,
                    limit: None,
                },
                vec![2],
            ),
        ],
        vec![
            Step::Literal(Value::Bool(true)),
            Step::If {
                condition: 1,
                body: vec![first()],
            },
        ],
        vec![Step::Repeat {
            count: 0,
            limit: 1,
            body: vec![first()],
        }],
        vec![
            first(),
            Step::Inline {
                body: vec![read(0, None), Step::Return(2)],
                output: WORD,
            },
        ],
        vec![
            Step::Inline {
                body: vec![Step::Return(0)],
                output: WORD,
            },
            init(0, WORD, 1),
        ],
    ] {
        let mut code = vec![literal()];
        code.extend(body);
        code.push(Step::Return(0));
        assert!(store.verify_shared(&[], WORD, &code).is_none(), "{code:?}");
    }
    let explicit = Store::new(Definitions::default(), &[Kind::Var], 0).unwrap();
    let code = [literal(), first(), read(0, None), Step::Return(2)];
    assert!(store.verify_shared(&[], WORD, &code).is_some());
    assert!(explicit.verify_for_emission(&[], WORD, &code).is_none());

    let defs = store.definitions();
    for ty in [
        Ty::Unit,
        Ty::SymbolId,
        Ty::FixedStr(4),
        Ty::Value(Type::Enum(0)),
        Ty::Value(Type::Ref(0)),
        Ty::Value(Type::NodeRef(0)),
        Ty::Value(Type::Struct(1)),
    ] {
        assert_eq!(ty.local_target(None, defs), None);
    }
    assert_eq!(Ty::Value(Type::Struct(0)).local_target(Some(2), defs), None);
    let nodes = vec![stm_ir::StructDef {
        name: "Link".into(),
        fields: vec![("next".into(), Type::NodeRef(0))],
    }]
    .into();
    assert_eq!(Ty::Value(Type::Struct(0)).local_target(None, &nodes), None);
}

#[test]
fn mutable_slots_count_toward_the_register_limit_even_for_literal_initializers() {
    let store = value_store();
    let mut code = vec![Step::Literal(Value::Constant(0))];
    code.extend((0..stm_ir::MAX_REGISTERS).map(|local| init(local, WORD, 0)));
    code.push(Step::Return(0));
    assert!(store.verify_shared(&[], WORD, &code).is_some());
    code.insert(code.len() - 1, read(0, None));
    assert!(store.verify_shared(&[], WORD, &code).is_none());
}

#[test]
fn nested_writes_exclude_callee_locals_and_deduplicate_field_updates() {
    use stm_ir::containers::written_locals;
    let code = [Step::Repeat {
        count: 0,
        limit: 4,
        body: vec![
            Step::If {
                condition: 1,
                body: vec![write(2, Some(0), 1)],
            },
            Step::OrElse {
                left: vec![write(2, Some(1), 1)],
                right: vec![Step::Match {
                    subject: 0,
                    id: 0,
                    arms: vec![vec![write(1, None, 0)]],
                    output: None,
                }],
                output: None,
            },
            Step::Inline {
                body: vec![write(0, None, 0)],
                output: WORD,
            },
        ],
    }];
    assert_eq!(written_locals(&code), [1, 2].into());
}

#[test]
fn nested_alternatives_save_each_modified_outer_value_once_per_entry() {
    use Step::*;
    use stm_ir::containers::BRANCH_FRAME_WORDS;
    let store = value_store();
    let pair = Ty::Value(Type::Struct(0));
    let wide = Ty::Value(Type::U64);
    let code = [
        Param(0),
        Param(1),
        Param(2),
        init(0, pair, 0),
        init(1, WORD, 2),
        OrElse {
            left: vec![
                write(0, Some(0), 1),
                OrElse {
                    left: vec![write(0, Some(1), 1), Retry],
                    right: vec![write(1, None, 2), Retry],
                    output: None,
                },
            ],
            right: vec![write(1, None, 2), Yield(2)],
            output: Some(WORD),
        },
        Return(5),
    ];
    let b = store
        .verify_shared(&[pair, wide, WORD], WORD, &code)
        .unwrap();
    // Both frames save a four-word record and a one-word scalar.
    let snapshot = 5;
    assert_eq!(b.ticks, 3 + 2 * (1 + 3 * snapshot) + 2 + 2 + 1 + 1);
    assert_eq!(
        b.temp_words,
        7 + 5 + 1 + 2 * (BRANCH_FRAME_WORDS + snapshot)
    );
    assert_eq!((b.reads, b.writes), (0, 0));
}

#[test]
fn helper_values_are_private_and_scratch_still_excludes_indirect_alternatives() {
    use Step::*;
    use stm_ir::containers::BRANCH_FRAME_WORDS;
    let store = value_store();
    let pair = Ty::Value(Type::Struct(0));
    let code = [
        Param(0),
        Param(1),
        init(0, pair, 0),
        OrElse {
            left: vec![
                Inline {
                    body: vec![init(0, WORD, 1), write(0, None, 1), Retry],
                    output: WORD,
                },
                Yield(3),
            ],
            right: vec![Yield(1)],
            output: Some(WORD),
        },
        read(0, Some(0)),
        Return(3),
    ];
    let b = store.verify_shared(&[pair, WORD], WORD, &code).unwrap();
    // No saved caller values. The helper writes only its own local zero.
    assert_eq!(b.ticks, 3 + 1 + 1 + 1 + 1 + 1 + 1);
    assert_eq!(b.temp_words, 5 + 4 + 1 + 1 + 1 + 2 + BRANCH_FRAME_WORDS);
    let helper = || Inline {
        body: vec![
            init(0, WORD, 0),
            OrElse {
                left: vec![write(0, None, 0), Retry],
                right: vec![read(0, None), Yield(3)],
                output: Some(WORD),
            },
            Return(3),
        ],
        output: WORD,
    };
    let plain = [
        Param(0),
        Step::Literal(Value::Constant(0)),
        helper(),
        Return(2),
    ];
    assert!(store.verify_shared(&[WORD], WORD, &plain).is_some());
    let scratch = [Param(0), decl(), helper(), Return(2)];
    assert!(store.verify_shared(&[WORD], WORD, &scratch).is_none());
}

#[test]
fn snapshot_reservation_can_overflow_a_nested_loop_even_for_a_right_only_write() {
    use Step::*;
    let store = value_store();
    let verify = |right| {
        let repeat = |step| Repeat {
            count: 0,
            limit: 32768,
            body: vec![step],
        };
        store.verify_shared(
            &[WORD],
            WORD,
            &[
                Param(0),
                init(0, WORD, 0),
                repeat(repeat(OrElse {
                    left: vec![Yield(0)],
                    right,
                    output: Some(WORD),
                })),
                Return(0),
            ],
        )
    };
    assert!(verify(vec![Yield(0)]).is_some());
    assert!(verify(vec![write(0, None, 0), Yield(0)]).is_none());
}

#[test]
fn typed_scratch_layout_checks_width_capacity_and_the_total_before_narrowing() {
    use stm_ir::containers::{LocalLayout, MAX_LOCAL_WORDS};
    let store = value_store();
    let defs = store.definitions();
    let check = |locals: &[Local]| LocalLayout::checked(locals, defs);
    let pair = Ty::Value(Type::Struct(0));
    let wide = Ty::Value(Type::U64);
    let exact = Local::Filled(pair, MAX_LOCAL_WORDS / 4);
    let layout = check(&[exact]).unwrap();
    assert_eq!(
        (layout.words, layout.ticks, layout.temp_words),
        (MAX_LOCAL_WORDS, MAX_LOCAL_WORDS, 8)
    );
    assert!(check(&[exact, Local::BitSet(1)]).is_none());
    let queue = Local::TypedQueue(wide, 32767);
    assert_eq!(check(&[queue]).unwrap().words, MAX_LOCAL_WORDS);
    assert_eq!(
        Local::TypedQueue(pair, u32::MAX).words(defs),
        Some(4 * u64::from(u32::MAX) + 2)
    );
    for bad in [
        Local::Filled(wide, 32769),
        Local::TypedVec(pair, 16384),
        Local::TypedStack(WORD, 65536),
        Local::TypedQueue(pair, u32::MAX),
        Local::Filled(wide, 0),
        Local::TypedVec(pair, 0),
        Local::TypedStack(wide, 0),
        Local::TypedQueue(wide, 0),
        Local::TypedVec(Ty::Value(Type::NodeRef(0)), 2),
        Local::TypedStack(Ty::Value(Type::Struct(1)), 2),
        Local::TypedQueue(Ty::SymbolId, 2),
        Local::Filled(Ty::Unit, 2),
    ] {
        assert!(check(&[bad]).is_none(), "{bad:?}");
    }
}

#[test]
fn typed_array_fills_must_be_pure_unique_and_in_declaration_order() {
    use Step::*;
    let store = value_store();
    let wide = Ty::Value(Type::U64);
    let fill = |local, value| LocalFill { local, value };
    let verify = |body: Vec<Step>| {
        let mut program = vec![
            Param(0),
            Param(1),
            LocalDecl(vec![
                Local::Filled(wide, 3),
                Local::Array(1),
                Local::Filled(wide, 1),
            ]),
        ];
        program.extend(body);
        program.push(Return(1));
        store.verify_shared(&[wide, WORD], WORD, &program)
    };
    let valid = verify(vec![fill(0, 0), init(0, WORD, 1), fill(2, 0)]).unwrap();
    assert_eq!((valid.ticks, valid.temp_words), (10, 18));
    for body in [
        vec![],
        vec![fill(0, 0)],
        vec![fill(2, 0), fill(0, 0)],
        vec![fill(0, 1), fill(2, 0)],
        vec![fill(0, 0), fill(0, 0), fill(2, 0)],
        vec![fill(0, 0), fill(1, 1), fill(2, 0)],
        vec![fill(0, 0), fill(2, 0), fill(2, 0)],
        vec![fill(0, 0), op(0, LocalMethod::Get, Some(1)), fill(2, 4)],
        vec![fill(0, 0), init(0, wide, 0), read(0, None), fill(2, 5)],
        vec![
            fill(0, 0),
            Repeat {
                count: 1,
                limit: 1,
                body: vec![fill(2, 0)],
            },
        ],
        vec![
            fill(0, 0),
            fill(2, 0),
            Inline {
                body: vec![fill(0, 0), Return(1)],
                output: WORD,
            },
        ],
    ] {
        assert!(verify(body).is_none());
    }
}

#[test]
fn typed_scratch_transfers_charge_element_width_and_do_not_touch_shared_logs() {
    use LocalMethod::*;
    use Step::*;
    let store = value_store();
    let pair = Ty::Value(Type::Struct(0));
    let set = |local, index, value| LocalSet {
        local,
        index,
        value,
    };
    let make = || {
        vec![
            Param(0),
            Param(1),
            LocalDecl(vec![
                Local::TypedQueue(pair, 3),
                Local::TypedStack(pair, 2),
                Local::TypedVec(pair, 4),
                Local::Filled(pair, 5),
            ]),
            LocalFill { local: 3, value: 0 },
        ]
    };
    let mut program = make();
    program.extend([
        op(0, PushBack, Some(0)),
        op(0, PopFront, None),
        op(1, Push, Some(5)),
        op(1, Pop, None),
        op(2, Push, Some(7)),
        set(2, 1, 0),
        op(2, Get, Some(1)),
        set(3, 1, 10),
        op(2, Clear, None),
        op(3, Len, None),
        op(3, Get, Some(1)),
        Return(14),
    ]);
    let checked = store
        .verify_for_emission(&[pair, WORD], pair, &program)
        .unwrap();
    assert_eq!(checked.local_words, (2 + 12) + (1 + 8) + (1 + 16) + 20);
    let b = checked.bounds;
    assert_eq!((b.reads, b.writes), (0, 0));
    assert_eq!(b.ticks, 3 + 2 + 1 + 20 + 9 * 4 + 2 + 1);
    assert_eq!(b.temp_words, 4 * 4 + 4 + 5 + 4 * 4 + 1);
    for invalid in [
        op(0, PushBack, Some(1)),
        op(1, Push, Some(1)),
        op(2, Push, Some(1)),
        op(3, Get, Some(0)),
        op(1, Get, Some(1)),
        set(0, 1, 0),
        set(1, 1, 0),
        set(2, 1, 1),
        set(3, 0, 0),
        set(3, 1, 1),
    ] {
        let mut program = make();
        program.extend([invalid, Return(0)]);
        assert!(
            store.verify_shared(&[pair, WORD], pair, &program).is_none(),
            "{program:?}"
        );
    }
}

#[test]
fn promoted_transfers_require_wide_values_of_the_declared_type() {
    let store = value_store();
    let wide = Ty::Value(Type::U64);
    let valid = |input, ty, value| {
        store
            .verify_shared(
                &[input],
                input,
                &[
                    Step::Param(0),
                    Step::LocalTransfer { ty, value },
                    Step::Return(0),
                ],
            )
            .is_some()
    };
    assert!(valid(wide, wide, 0));
    assert!(!valid(WORD, WORD, 0));
    assert!(!valid(wide, Ty::Value(Type::I64), 0));
    assert!(!valid(wide, wide, 1));
}
