use stm_ir::{
    Definitions, StructDef, Type, Value,
    containers::{
        Binary, Kind, Local, LocalLayout,
        Method::*,
        Operation, Shared,
        Step::{self, *},
        Store, Ty, program_hash,
    },
};

const U: Ty = Ty::Value(Type::U32);
const W: Ty = Ty::Value(Type::U64);
const B: Ty = Ty::Value(Type::Bool);
const R: Ty = Ty::Ref(1);
const NODE: Ty = Ty::Node(1, 0);

fn definitions() -> Definitions {
    vec![
        StructDef {
            name: "Node".into(),
            fields: vec![
                ("key".into(), Type::U64),
                ("left".into(), Type::NodeRef(0)),
                ("right".into(), Type::NodeRef(0)),
            ],
        },
        StructDef {
            name: "Data".into(),
            fields: vec![("n".into(), Type::U32)],
        },
        StructDef {
            name: "Nested".into(),
            fields: vec![("data".into(), Type::Struct(1))],
        },
    ]
    .into()
}

fn fixed(kind: Kind) -> Shared {
    Shared {
        kind,
        capacity: match kind {
            Kind::Pool(_, n) => n,
            _ => 1,
        },
        initial: None,
    }
}

fn store(n: u32) -> Store {
    Store::shared(
        definitions(),
        &[
            fixed(Kind::Root(1)),
            fixed(Kind::Pool(0, n)),
            fixed(Kind::Pool(0, n)),
            fixed(Kind::Root(1)),
            fixed(Kind::Pool(1, 1)),
            fixed(Kind::List(U)),
        ],
    )
    .unwrap()
}

fn op(field: usize, method: stm_ir::containers::Method) -> Operation {
    Operation {
        field,
        method,
        limit: None,
    }
}

fn call(op: Operation, args: &[usize]) -> Step {
    Call(op, args.to_vec())
}

#[test]
fn dedicated_ranges_preserve_container_pool_and_resolve_forward_roots() {
    let s = store(3);
    let ranges: Vec<_> = s
        .fields()
        .iter()
        .map(|f| (f.base, f.header, f.node))
        .collect();
    assert_eq!(
        ranges,
        [
            (0, 1, 0),
            (1, 19, 0),
            (20, 19, 0),
            (39, 1, 0),
            (40, 4, 0),
            (44, 3, 3)
        ]
    );
    assert_eq!(s.shared_layout().unwrap().fixed, (47, 1, 3));
    assert_eq!(s.incoming_bound(1), Some(8));
    assert_eq!(s.incoming_bound(2), Some(6));
    assert_eq!(s.incoming_bound(4), Some(0));
    assert_eq!(s.incoming_bound(5), None);
    assert_eq!(s.node_target(1, None), Some((NODE, 0)));
    assert_eq!(s.node_target(1, Some(0)), Some((W, 0)));
    assert_eq!(s.node_target(1, Some(1)), Some((R, 2)));
    assert_eq!(s.node_target(2, Some(2)), Some((Ty::Ref(2), 3)));
    assert_eq!(s.node_target(2, Some(3)), None);
    assert_eq!(
        s.node_target(4, None),
        Some((Ty::Value(Type::Struct(1)), 0))
    );
    assert_eq!(s.node_target(5, None), None);
}

#[test]
fn declarations_check_ownership_capacity_element_and_absolute_prefix() {
    let pool = fixed(Kind::Pool(0, 1));
    let root = fixed(Kind::Root(0));
    let valid = |fields: &[Shared]| Store::shared(definitions(), fields).is_some();
    assert!(valid(&[pool, root]));
    for wrong in [
        fixed(Kind::Pool(0, 0)),
        fixed(Kind::Pool(0, 1 << 31)),
        fixed(Kind::Pool(2, 1)),
        fixed(Kind::Pool(usize::MAX, 1)),
        Shared {
            initial: Some(0),
            ..pool
        },
        Shared {
            capacity: 2,
            ..pool
        },
        fixed(Kind::List(U)),
        fixed(Kind::Root(0)),
    ] {
        assert!(!valid(&[wrong, root]), "{wrong:?}");
    }
    for wrong in [
        fixed(Kind::Root(usize::MAX)),
        Shared {
            initial: Some(1),
            ..root
        },
        Shared {
            capacity: 2,
            ..root
        },
    ] {
        assert!(!valid(&[pool, wrong]));
    }
    let max = (u32::MAX - 1) / 3;
    let large = fixed(Kind::Pool(1, max));
    assert!(valid(&[large, root, root]));
    assert!(!valid(&[large, root, root, root]));
    assert!(!valid(&[fixed(Kind::Pool(1, max + 1))]));
    assert!(Store::new(definitions(), &[pool.kind], 1).is_none());
    assert!(Store::new(definitions(), &[root.kind], 1).is_none());
}

#[test]
fn signatures_and_costs_charge_selected_words_and_links_only() {
    for capacity in [3, 1000] {
        let s = store(capacity);
        let check = |operation, args: &[Ty], output, expected| {
            let (ty, cost) = s.verify(operation, args).unwrap();
            assert_eq!(ty, output);
            assert_eq!((cost.reads, cost.writes, cost.ticks), expected);
            assert_eq!(s.logical_result(operation, args), Some(output));
            assert!(
                s.verify(
                    Operation {
                        limit: Some(1),
                        ..operation
                    },
                    args
                )
                .is_none()
            );
        };
        check(op(1, Null), &[], R, (0, 0, 1));
        check(op(1, SameRef), &[R, R], B, (0, 0, 1));
        check(op(1, IsNull), &[R], B, (0, 0, 1));
        check(op(1, Alloc), &[], R, (3, 7, 11));
        check(op(1, Free), &[R], Ty::Unit, (9, 7, 19));
        check(op(0, Read), &[], R, (2, 0, 4));
        check(op(3, Write), &[R], Ty::Unit, (5, 3, 10));
        check(op(1, NodeRead(None)), &[R], NODE, (7, 0, 10));
        check(op(1, NodeWrite(None)), &[R, NODE], Ty::Unit, (11, 8, 22));
        check(op(1, NodeRead(Some(1))), &[R], R, (3, 0, 5));
        check(op(1, NodeWrite(Some(2))), &[R, R], Ty::Unit, (6, 3, 11));
        check(op(1, NodeRead(Some(0))), &[R], W, (3, 0, 4));
        check(op(1, NodeWrite(Some(0))), &[R, W], Ty::Unit, (1, 2, 4));
        check(
            op(4, NodeWrite(None)),
            &[Ty::Ref(4), Ty::Value(Type::Struct(1))],
            Ty::Unit,
            (1, 1, 3),
        );
    }
}

#[test]
fn malformed_operations_cannot_expose_or_address_internal_words() {
    let s = store(3);
    let wrong = Ty::Ref(2);
    let invalid = |operation, args: &[Ty]| {
        assert!(
            s.verify(operation, args).is_none(),
            "{operation:?} {args:?}"
        );
    };
    invalid(op(1, Read), &[]);
    invalid(op(1, Len), &[]);
    invalid(op(0, Len), &[]);
    invalid(op(1, Write), &[U]);
    invalid(op(0, Write), &[wrong]);
    invalid(op(0, ReadField(0)), &[]);
    invalid(op(1, SameRef), &[R, wrong]);
    invalid(op(1, Free), &[wrong]);
    invalid(op(1, NodeWrite(None)), &[R, Ty::Node(2, 0)]);
    invalid(op(1, NodeWrite(Some(1))), &[R, wrong]);
    invalid(op(1, NodeWrite(Some(1))), &[R, U]);
    invalid(op(1, NodeRead(Some(9))), &[R]);
    invalid(op(1, NodeRead(None)), &[U]);
    invalid(op(1, NodeRead(None)), &[wrong]);
    invalid(op(5, NodeRead(None)), &[Ty::Ref(5)]);
    for id in [0, 5, usize::MAX] {
        invalid(op(id, Null), &[]);
        invalid(op(id, Alloc), &[]);
        invalid(op(id, Free), &[Ty::Ref(id)]);
    }
}

#[test]
fn internal_values_are_excluded_from_abi_storage_and_scratch() {
    let s = store(3);
    for ty in [
        R,
        NODE,
        Ty::Value(Type::Struct(0)),
        Ty::Value(Type::NodeRef(0)),
        Ty::Value(Type::Ref(1)),
        Ty::Array(Type::Struct(0), 2),
    ] {
        assert!(s.verify_shared(&[ty], U, &[Param(0), Retry]).is_none());
        assert!(s.verify_shared(&[], ty, &[Retry]).is_none());
        for kind in [
            Kind::Value(ty, None),
            Kind::List(ty),
            Kind::RingDeque(ty, 1),
            Kind::Tree(U, Some(ty), 4, 1),
        ] {
            assert!(
                Store::shared(definitions(), &[fixed(Kind::Pool(0, 1)), fixed(kind)]).is_none()
            );
        }
        for local in [
            Local::Filled(ty, 1),
            Local::TypedStack(ty, 1),
            Local::TypedQueue(ty, 1),
            Local::TypedVec(ty, 1),
        ] {
            assert!(LocalLayout::checked(&[local], s.definitions()).is_none());
        }
    }
    assert!(s.check_logical(&[R], R, &[Param(0), Return(0)]).is_ok());
    for ty in [NODE, Ty::Ref(0), Ty::Ref(5), Ty::Ref(usize::MAX)] {
        assert!(s.check_logical(&[ty], U, &[Param(0), Retry]).is_err());
        assert!(s.check_logical(&[], ty, &[Retry]).is_err());
    }
}

#[test]
fn construction_projection_and_helper_aliases_preserve_the_pool() {
    let s = store(3);
    let program = |ty, second, suffix| {
        let mut code = vec![
            Literal(Value::U64(42)),
            call(op(1, Null), &[]),
            call(op(second, Null), &[]),
            Construct {
                ty,
                tag: 0,
                fields: vec![0, 1, 2],
            },
        ];
        code.extend(suffix);
        s.verify_shared(&[], W, &code)
    };
    assert!(
        program(
            NODE,
            1,
            vec![
                Project(3, "left".into()),
                call(op(1, NodeWrite(None)), &[4, 3]),
                Project(3, "key".into()),
                Return(6)
            ]
        )
        .is_some()
    );
    for (ty, second) in [
        (NODE, 2),
        (Ty::Node(2, 0), 1),
        (Ty::Node(4, 0), 1),
        (Ty::Node(1, 1), 1),
        (Ty::Value(Type::Struct(0)), 1),
    ] {
        assert!(program(ty, second, vec![Return(0)]).is_none());
    }
    for bad in [
        Project(3, "incoming".into()),
        Inline {
            body: vec![Project(3, "left".into()), Return(4)],
            output: R,
        },
        Inline {
            body: vec![Retry],
            output: NODE,
        },
        Inline {
            body: vec![Return(1)],
            output: Ty::Ref(2),
        },
        Binary(Binary::Eq, 1, 1),
        Binary(Binary::Lt, 1, 1),
        Cast(1, U),
        Cast(0, R),
        call(op(5, PushBack), &[1]),
    ] {
        assert!(program(NODE, 1, vec![bad, Return(0)]).is_none());
    }
}

#[test]
fn cursor_survives_control_flow_but_discarded_branch_registers_do_not() {
    let s = store(3);
    let read = || LocalRead {
        local: 0,
        field: None,
    };
    let set = |value| LocalWrite {
        local: 0,
        field: None,
        value,
    };
    let code = |init, right| {
        [
            call(op(1, init), &[]),
            LocalInit {
                local: 0,
                ty: R,
                value: 0,
            },
            Literal(Value::Constant(2)),
            Repeat {
                count: 2,
                limit: 2,
                body: vec![
                    read(),
                    Inline {
                        body: vec![call(op(1, NodeRead(Some(1))), &[4]), Return(5)],
                        output: R,
                    },
                    set(5),
                ],
            },
            OrElse {
                left: vec![call(op(1, Alloc), &[]), set(4), Retry],
                right,
                output: Some(R),
            },
            call(op(1, IsNull), &[4]),
            Return(5),
        ]
    };
    let valid = || vec![read(), Yield(4)];
    let bounds = s.verify_shared(&[], B, &code(Null, valid())).unwrap();
    assert_eq!((bounds.reads, bounds.writes), (9, 7));
    assert!(s.verify_shared(&[], B, &code(Alloc, valid())).is_none());
    for invalid in [
        vec![Yield(4)],
        vec![call(op(2, Null), &[]), Yield(4)],
        vec![call(op(2, Null), &[]), set(4), Yield(0)],
    ] {
        assert!(s.verify_shared(&[], B, &code(Null, invalid)).is_none());
    }
}

#[test]
fn fingerprints_include_roots_pool_identity_and_pure_operations() {
    let hash = |root, pool, method| {
        let s = Store::shared(
            definitions(),
            &[
                fixed(Kind::Root(root)),
                fixed(Kind::Pool(0, 1)),
                fixed(Kind::Pool(0, 1)),
            ],
        )
        .unwrap();
        let code = [
            call(op(pool, method), &[]),
            call(op(pool, IsNull), &[0]),
            Return(1),
        ];
        s.verify_shared(&[], B, &code).unwrap();
        program_hash(&s, &[], B, &code)
    };
    let original = hash(1, 1, Null);
    assert_ne!(original, hash(2, 1, Null));
    assert_ne!(original, hash(1, 2, Null));
    assert_ne!(original, hash(1, 1, Alloc));
}
