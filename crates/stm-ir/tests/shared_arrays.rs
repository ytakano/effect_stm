use stm_ir::{
    Definitions, EnumDef, StructDef, Type, TypeDef, Value,
    containers::{
        BRANCH_FRAME_WORDS, Binary, Kind, Local, LocalMethod, MAX_ARRAY_TEMP_WORDS,
        MAX_ARRAY_WORDS, Method, Operation, Shared,
        Step::{self, *},
        Store, Ty, VerificationError, program_hash,
    },
};

const WORD: Ty = Ty::Value(Type::U32);
const SITE: Ty = Ty::Value(Type::Struct(0));
const BLOCK: Ty = Ty::Array(Type::Struct(0), 256);

fn defs() -> Definitions {
    let record = |name: &str| {
        TypeDef::Struct(StructDef {
            name: name.into(),
            fields: vec![("state".into(), Type::U32), ("peer".into(), Type::U32)],
        })
    };
    Definitions::new(vec![
        record("Site"),
        record("Pair"),
        TypeDef::Struct(StructDef {
            name: "Link".into(),
            fields: vec![("next".into(), Type::NodeRef(2))],
        }),
        TypeDef::Enum(EnumDef {
            name: "Choice".into(),
            variants: vec![StructDef {
                name: "Only".into(),
                fields: vec![],
            }],
        }),
    ])
}

fn deque(ty: Ty, capacity: u32, initial: Option<u32>) -> Shared {
    Shared {
        kind: Kind::RingDeque(ty, capacity),
        capacity,
        initial,
    }
}

fn store() -> Store {
    Store::shared(defs(), &[deque(BLOCK, 2, None)]).unwrap()
}

fn op(field: usize, method: Method) -> Operation {
    Operation {
        field,
        method,
        limit: None,
    }
}

#[test]
fn placement_uses_encoded_width_and_only_growable_arrays_resize_segments() {
    for (width, slots, count) in [(1, 8, 3), (64, 8, 3), (65, 1, 10), (4096, 1, 10)] {
        let ty = Ty::Array(Type::U32, width);
        let s = Store::shared(defs(), &[deque(ty, 10, None), deque(ty, 10, Some(1))]).unwrap();
        let plan = s.shared_layout().unwrap();
        assert_eq!(s.fields()[0].header, 2 + 10 * width);
        assert_eq!(s.fields()[1].kind, Kind::VecDeque(ty, slots));
        let payload = 4 + slots * width;
        assert_eq!(s.fields()[1].node, payload);
        assert_eq!(plan.per_segment, count.min((4096 / (payload + 3)).max(1)));
        assert_eq!(plan.segments, count.div_ceil(plan.per_segment));
        assert_eq!(plan.initial_segments, 1);
    }
    for (initial, segments) in [(0, 0), (4, 1), (7, 1), (8, 2), (4096, 586)] {
        let s = Store::shared(defs(), &[deque(BLOCK, 4096, Some(initial))]).unwrap();
        let plan = s.shared_layout().unwrap();
        assert_eq!(plan.growable, Some((3, 4102, 516)));
        assert_eq!(
            (plan.per_segment, plan.segments, plan.initial_segments),
            (7, 586, segments)
        );
    }
    let scalar = deque(WORD, 4096, Some(0));
    let s = Store::shared(defs(), &[deque(BLOCK, 1, None), scalar]).unwrap();
    assert_eq!(s.shared_layout().unwrap().per_segment, 64);
    let mixed = Store::shared(defs(), &[deque(BLOCK, 2, Some(1)), scalar]).unwrap();
    assert_eq!(mixed.shared_layout().unwrap().per_segment, 7);
    assert_eq!(mixed.layout(), (6, 518, 516));
    let scalar_cost = mixed.verify(op(1, Method::PushBack), &[WORD]).unwrap().1;
    assert_eq!(scalar_cost.writes, 24 + 1 + 516);
}

#[test]
fn queue_operations_and_moves_preserve_array_identity_and_charge_both_ends() {
    let s = Store::shared(
        defs(),
        &[
            deque(BLOCK, 2, None),
            Shared {
                kind: Kind::RingQueue(BLOCK, 8),
                capacity: 8,
                initial: Some(0),
            },
            deque(Ty::Array(Type::Struct(1), 256), 2, None),
        ],
    )
    .unwrap();
    let fixed = s.verify(op(0, Method::PushFront), &[BLOCK]).unwrap().1;
    let grow = s.verify(op(1, Method::PushBack), &[BLOCK]).unwrap().1;
    assert_eq!((fixed.reads, fixed.writes, fixed.ticks), (514, 514, 1032));
    assert_eq!((grow.reads, grow.writes, grow.ticks), (552, 1052, 1637));
    assert_eq!(s.verify(op(1, Method::PeekFront), &[]).unwrap().1.writes, 0);
    let moved = s.verify(op(0, Method::MoveTo(1)), &[]).unwrap().1;
    assert_eq!((moved.reads, moved.writes, moved.ticks), (1066, 1566, 2669));
    assert!(moved.temp_words >= 2 * 512);
    for method in [Method::PopBack, Method::PeekBack, Method::MoveTo(2)] {
        assert!(s.verify(op(1, method), &[]).is_none());
    }
    for ty in [
        SITE,
        Ty::Array(Type::Struct(1), 256),
        Ty::Array(Type::U32, 512),
        Ty::Array(Type::Struct(0), 255),
    ] {
        assert!(s.verify(op(1, Method::PushBack), &[ty]).is_none());
    }
}

#[test]
fn reject_invalid_elements_positions_and_overflow_even_in_unused_signatures() {
    let s = store();
    for ty in [
        Ty::Array(Type::U32, 0),
        Ty::Array(Type::U32, MAX_ARRAY_WORDS + 1),
        Ty::Array(Type::U64, u32::MAX),
        Ty::Array(Type::Enum(3), 1),
        Ty::Array(Type::Struct(2), 1),
        Ty::Array(Type::Struct(3), 1),
        Ty::Array(Type::Struct(usize::MAX), 1),
        Ty::Array(Type::Ref(0), 1),
    ] {
        assert!(ty.words(s.definitions()).is_none());
        assert!(Store::shared(defs(), &[deque(ty, 2, None)]).is_none());
        assert!(s.verify_shared(&[], ty, &[Retry]).is_none());
        assert!(s.verify_shared(&[ty], WORD, &[Param(0), Retry]).is_none());
    }
    let one = Ty::Array(Type::U32, 1);
    for kind in [
        Kind::Value(one, None),
        Kind::Value(one, Some(1)),
        Kind::List(one),
        Kind::Tree(one, None, 4, 1),
        Kind::Tree(WORD, Some(one), 4, 1),
    ] {
        assert!(
            Store::shared(
                defs(),
                &[Shared {
                    kind,
                    capacity: 1,
                    initial: None
                }]
            )
            .is_none()
        );
    }
    for kind in [
        Kind::RingDeque(one, 1),
        Kind::RingQueue(one, 1),
        Kind::VecDeque(one, 1),
    ] {
        assert!(Store::new(defs(), &[kind], 1).is_none());
    }
    let explicit = Store::new(defs(), &[Kind::Var], 0).unwrap();
    assert!(explicit.verify_for_emission(&[], one, &[Retry]).is_none());
    assert!(
        explicit
            .verify_for_emission(&[one], WORD, &[Param(0), Retry])
            .is_none()
    );
    let build = [
        Literal(Value::Constant(0)),
        ArrayRepeat { ty: one, value: 0 },
        Retry,
    ];
    assert!(explicit.verify_for_emission(&[], WORD, &build).is_none());
    for initial in [None, Some(0)] {
        assert!(Store::shared(defs(), &[deque(BLOCK, u32::MAX, initial)]).is_none());
    }
    assert_eq!(
        Ty::Array(Type::F64, 2048).words(s.definitions()),
        Some(MAX_ARRAY_WORDS)
    );
}

#[test]
fn construction_preserves_operand_order_and_rejects_malformed_registers() {
    let s = store();
    let pair = Ty::Array(Type::U32, 2);
    let make = |ty, values| ArrayLiteral { ty, values };
    let program = |step| [Param(0), Param(1), step, Return(2)];
    let hash = |step| {
        let code = program(step);
        let cost = s.verify_shared(&[WORD, WORD], pair, &code).unwrap();
        assert_eq!((cost.ticks, cost.temp_words), (4, 6));
        program_hash(&s, &[WORD, WORD], pair, &code)
    };
    let ordered = hash(make(pair, vec![0, 1]));
    assert_ne!(ordered, hash(make(pair, vec![1, 0])));
    assert_ne!(
        hash(make(pair, vec![0, 0])),
        hash(ArrayRepeat { ty: pair, value: 0 })
    );
    for step in [
        make(pair, vec![0]),
        make(pair, vec![0, 1]),
        make(pair, vec![0, 2]),
        make(WORD, vec![0]),
        ArrayRepeat { ty: pair, value: 1 },
        ArrayRepeat { ty: WORD, value: 0 },
        ArrayRepeat {
            ty: pair,
            value: usize::MAX,
        },
    ] {
        assert!(
            s.verify_shared(&[WORD, SITE], pair, &program(step))
                .is_none()
        );
    }
    let one = Ty::Array(Type::U32, 1);
    for step in [
        Step::Binary(Binary::Eq, 0, 0),
        Step::Binary(Binary::Add, 0, 0),
        ArrayRepeat { ty: one, value: 0 },
        LocalInit {
            local: 0,
            ty: one,
            value: 0,
        },
    ] {
        assert!(
            s.verify_shared(&[one], one, &[Param(0), step, Return(0)])
                .is_none()
        );
    }
}

#[test]
fn array_transfers_follow_nested_returns_and_retry_paths() {
    let s = store();
    let code = [
        Param(0),
        LocalTransfer {
            ty: BLOCK,
            value: 0,
        },
        Inline {
            body: vec![Return(0)],
            output: BLOCK,
        },
        OrElse {
            left: vec![Call(op(0, Method::PushBack), vec![2]), Retry],
            right: vec![Yield(2)],
            output: Some(BLOCK),
        },
        Return(3),
    ];
    let cost = s.verify_shared(&[BLOCK], BLOCK, &code).unwrap();
    // Parameter, helper argument, helper result, branch yield, final return.
    assert_eq!(cost.ticks, 5 * 512 + 1032 + 3);
    assert_eq!(
        cost.temp_words,
        4 * 512 + 4 * 512 + 128 + BRANCH_FRAME_WORDS
    );
    let one = Ty::Array(Type::U32, 1);
    let one_arg = [Param(0), LocalTransfer { ty: one, value: 0 }, Return(0)];
    assert_eq!(s.verify_shared(&[one], one, &one_arg).unwrap().ticks, 3);
}

fn local(method: LocalMethod, operand: Option<usize>) -> Step {
    LocalOp {
        local: 0,
        method,
        operand,
    }
}

#[test]
fn scratch_transfers_require_a_filled_array_and_do_not_consume_shared_logs() {
    use LocalMethod::*;
    let s = store();
    let decl = || LocalDecl(vec![Local::Filled(SITE, 256)]);
    let fill = || LocalFill { local: 0, value: 0 };
    let to_array = || local(ToArray, None);
    let code = [
        Param(0),
        decl(),
        fill(),
        to_array(),
        local(CopyFrom, Some(3)),
        Return(3),
    ];
    let checked = s.verify_for_emission(&[SITE], BLOCK, &code).unwrap();
    assert_eq!(checked.local_words, 512);
    let cost = checked.bounds;
    assert_eq!((cost.ticks, cost.reads, cost.writes), (4 * 512, 0, 0));
    assert_eq!(cost.temp_words, 2 + 4 + 2 + 512 + 512);
    for code in [
        vec![decl(), to_array(), fill()],
        vec![decl(), fill(), local(ToArray, Some(0))],
        vec![decl(), fill(), local(CopyFrom, None)],
        vec![decl(), fill(), local(CopyFrom, Some(0))],
        vec![
            decl(),
            fill(),
            ArrayRepeat {
                ty: Ty::Array(Type::Struct(0), 255),
                value: 0,
            },
            local(CopyFrom, Some(3)),
        ],
        vec![LocalDecl(vec![Local::Array(4097)]), to_array()],
        vec![LocalDecl(vec![Local::Queue(1)]), to_array()],
        vec![LocalDecl(vec![Local::Stack(1)]), to_array()],
        vec![LocalDecl(vec![Local::Vec(1)]), to_array()],
        vec![LocalDecl(vec![Local::BitSet(1)]), to_array()],
    ] {
        let mut program = vec![Param(0)];
        program.extend(code);
        program.push(Retry);
        assert!(
            s.verify_shared(&[SITE], SITE, &program).is_none(),
            "{program:?}"
        );
    }
    let wide = [
        LocalDecl(vec![Local::Array(4097)]),
        local(Len, None),
        Return(1),
    ];
    assert!(s.verify_shared(&[], WORD, &wide).is_some());
}

#[test]
fn loops_scale_array_ticks_but_reuse_temporaries_and_reject_overflow() {
    let s = store();
    let transfer = || local(LocalMethod::ToArray, None);
    let run = |body| {
        s.verify_shared(
            &[WORD],
            WORD,
            &[
                Param(0),
                LocalDecl(vec![Local::Array(MAX_ARRAY_WORDS)]),
                Repeat {
                    count: 0,
                    limit: 32768,
                    body,
                },
                Return(0),
            ],
        )
    };
    let cost = run(vec![transfer()]).unwrap();
    assert_eq!(cost.ticks, 4096 + 2 + 32768 * 4097);
    assert_eq!(cost.temp_words, 1 + 4 + 1 + 4096);
    assert!(
        run(vec![Repeat {
            count: 0,
            limit: 32768,
            body: vec![transfer()]
        }])
        .is_none()
    );
}

#[test]
fn register_component_and_temporary_limits_are_independent() {
    let s = store();
    let max = Ty::Array(Type::U32, MAX_ARRAY_WORDS);
    let mut code = (0..16).map(Param).collect::<Vec<_>>();
    code.push(Retry);
    let cost = s.verify_shared(&[max; 16], WORD, &code).unwrap();
    assert_eq!(cost.temp_words, MAX_ARRAY_TEMP_WORDS);
    code.insert(16, Literal(Value::Constant(0)));
    assert_eq!(
        s.check_for_emission(&[max; 16], WORD, &code).unwrap_err(),
        VerificationError::ArrayTempWords(MAX_ARRAY_TEMP_WORDS + 1),
    );
    code[16] = Param(16);
    assert!(s.verify_shared(&[BLOCK; 17], WORD, &code).is_none());
    let mut code = vec![Param(0)];
    code.extend((0..64).map(|_| ArrayRepeat {
        ty: BLOCK,
        value: 0,
    }));
    code.push(Return(64));
    assert!(s.verify_shared(&[SITE], BLOCK, &code).is_some());
    code.insert(
        65,
        ArrayRepeat {
            ty: BLOCK,
            value: 0,
        },
    );
    assert!(s.verify_shared(&[SITE], BLOCK, &code).is_none());
}
