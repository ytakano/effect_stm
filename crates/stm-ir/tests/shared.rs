use stm_ir::{
    Definitions, SEGMENTED_HEADER_WORDS, StructDef, Type,
    containers::{Kind, Method::*, Operation, Shared, Store, Ty},
};

const WORD: Ty = Ty::Value(Type::U32);
const WIDE: Ty = Ty::Value(Type::I64);

fn field(kind: Kind, capacity: u32, initial: Option<u32>) -> Shared {
    Shared {
        kind,
        capacity,
        initial,
    }
}

#[test]
fn segment_planning_uses_both_partial_ends_and_the_minimum_tree_fill() {
    let store = Store::shared(
        Definitions::default(),
        &[
            field(Kind::RingQueue(WORD, 256), 256, None),
            field(Kind::RingDeque(WORD, 4096), 4096, Some(128)),
            field(Kind::Tree(WORD, Some(WIDE), 4, 1), 1024, Some(0)),
            field(Kind::Value(WORD, None), 1, None),
        ],
    )
    .unwrap();
    let layout = store.shared_layout().unwrap();
    assert_eq!(layout.fixed, (265, 0, 1));
    assert_eq!(layout.growable, Some((265, 513 + 1023, 14)));
    assert_eq!(
        (layout.per_segment, layout.segments, layout.initial_segments),
        (64, 24, 1)
    );
    assert_eq!(store.fields()[1].kind, Kind::VecDeque(WORD, 8));
    assert_eq!(store.fields()[2].kind, Kind::Tree(WORD, Some(WIDE), 4, 10));
    assert_eq!(store.fields()[3].base, 264);
}

#[test]
fn independent_pool_strides_and_segment_rounding() {
    let store = Store::shared(
        Definitions::default(),
        &[
            field(Kind::List(WIDE), 2, None),
            field(Kind::Tree(WORD, None, 4, 1), 5, None),
            field(Kind::List(WORD), 64, Some(64)),
            field(Kind::RingDeque(WIDE, 1), 1, Some(1)),
        ],
    )
    .unwrap();
    let layout = store.shared_layout().unwrap();
    assert_eq!(layout.fixed, (12, 2 + 3, 10));
    let fixed_words = 12 + SEGMENTED_HEADER_WORDS + 5 * 13;
    assert_eq!(store.layout(), (fixed_words, 128, 6));
    assert_eq!(
        (layout.per_segment, layout.segments, layout.initial_segments),
        (64, 2, 2)
    );
    assert_eq!(store.fields()[3].kind, Kind::VecDeque(WIDE, 1));
}

#[test]
fn reject_inconsistent_or_unrepresentable_physical_shapes() {
    let invalid =
        |fields: &[Shared]| assert!(Store::shared(Definitions::default(), fields).is_none());
    invalid(&[]);
    invalid(&[field(Kind::List(WORD), 1, None); 33]);
    for decl in [
        field(Kind::List(WORD), 0, None),
        field(Kind::List(WORD), 1, Some(2)),
        field(Kind::Value(WORD, None), 1, Some(0)),
        field(Kind::Value(WORD, Some(2)), 1, None),
        field(Kind::Value(Ty::Value(Type::Ref(0)), None), 1, None),
        field(Kind::Value(Ty::SymbolId, None), 1, None),
        field(Kind::RingDeque(WORD, 2), 3, None),
        field(Kind::VecDeque(WORD, 1), 1, None),
        field(Kind::Value(WIDE, Some(u32::MAX)), u32::MAX, None),
        field(Kind::Tree(WORD, None, 4, 1), u32::MAX, None),
        field(Kind::List(WORD), u32::MAX, Some(0)),
    ] {
        invalid(&[decl]);
    }
    let big = field(Kind::Value(WORD, Some(u32::MAX - 20)), u32::MAX - 20, None);
    invalid(&[big, field(Kind::List(WORD), 1, Some(0))]);
    invalid(&[big, big]);
}

#[test]
fn whole_values_and_members_charge_only_the_addressed_words() {
    let defs = Definitions::from(vec![StructDef {
        name: "Entry".into(),
        fields: vec![("id".into(), Type::U32), ("age".into(), Type::I64)],
    }]);
    let entry = Ty::Value(Type::Struct(0));
    let store = Store::shared(
        defs,
        &[
            field(Kind::Value(entry, Some(1)), 1, None),
            field(Kind::Value(entry, None), 1, None),
        ],
    )
    .unwrap();
    assert_eq!(store.layout(), (6, 0, 1));
    let verify = |field, method, args: &[Ty]| {
        store
            .verify(
                Operation {
                    field,
                    method,
                    limit: None,
                },
                args,
            )
            .map(|(t, b)| (t, b.reads, b.writes, b.ticks))
    };
    assert_eq!(verify(0, Read, &[WORD]), Some((entry, 3, 0, 4)));
    assert_eq!(
        verify(0, WriteField(1), &[WORD, WIDE]),
        Some((Ty::Unit, 0, 2, 3))
    );
    assert_eq!(verify(1, ReadField(0), &[]), Some((WORD, 1, 0, 2)));
    assert_eq!(verify(1, Write, &[entry]), Some((Ty::Unit, 0, 3, 4)));
    assert_eq!(verify(0, Read, &[]), None);
    assert_eq!(verify(0, Read, &[WIDE]), None);
    assert_eq!(verify(0, WriteField(0), &[WORD, WIDE]), None);
    assert_eq!(verify(1, Write, &[WORD, entry]), None);
    assert_eq!(verify(1, ReadField(2), &[]), None);
    assert_eq!(verify(1, Len, &[]), None);
}

#[test]
fn moves_check_logical_queue_methods_types_and_both_costs() {
    let store = Store::shared(
        Definitions::default(),
        &[
            field(Kind::List(WORD), 3, None),
            field(Kind::RingQueue(WORD, 2), 2, Some(0)),
            field(Kind::RingDeque(WIDE, 3), 3, None),
        ],
    )
    .unwrap();
    let verify = |field, method, limit, args: &[Ty]| {
        store.verify(
            Operation {
                field,
                method,
                limit,
            },
            args,
        )
    };
    assert!(verify(1, PushFront, None, &[WORD]).is_none());
    assert!(verify(1, PeekBack, None, &[]).is_none());
    assert!(verify(1, PopBack, None, &[]).is_none());
    assert!(verify(0, MoveTo(1), None, &[]).is_none());
    assert!(verify(0, MoveTo(0), Some(1), &[WORD]).is_none());
    assert!(verify(1, MoveTo(2), None, &[]).is_none());
    assert!(verify(1, MoveTo(0), None, &[]).is_some());
    let remove = verify(0, Remove, Some(2), &[WORD]).unwrap().1;
    let push = verify(1, PushBack, None, &[WORD]).unwrap().1;
    let moved = verify(0, MoveTo(1), Some(2), &[WORD]).unwrap().1;
    assert_eq!(moved.reads, remove.reads + push.reads);
    assert_eq!(moved.writes, remove.writes + push.writes);
    assert_eq!(moved.ticks, remove.ticks + push.ticks);
}

#[test]
fn scan_costs_are_bounded_by_the_collection_even_in_a_large_mixed_store() {
    let shared = Store::shared(
        Definitions::default(),
        &[
            field(Kind::List(WORD), 1, None),
            field(Kind::Tree(WORD, Some(WORD), 4, 1), 6, Some(0)),
            field(Kind::List(WORD), 100_000, Some(0)),
        ],
    )
    .unwrap();
    for (field, capacity) in [(0, 1), (1, 6)] {
        let cost = |limit| {
            let op = Operation {
                field,
                method: At,
                limit: Some(limit),
            };
            let (_, b) = shared.verify(op, &[WORD]).unwrap();
            (b.reads, b.writes, b.ticks, b.temp_words)
        };
        assert_eq!(cost(u32::MAX), cost(capacity));
        assert!(cost(capacity).0 > cost(0).0);
        assert!(cost(capacity).0 < 1024);
    }
    let physical = Store::new(Definitions::default(), &[Kind::List(WORD)], 32).unwrap();
    assert!(
        physical
            .verify(
                Operation {
                    field: 0,
                    method: At,
                    limit: Some(u32::MAX)
                },
                &[WORD]
            )
            .is_none()
    );
}

#[test]
fn relinking_costs_do_not_depend_on_payload_width() {
    let cost = |item| {
        let store = Store::shared(
            Definitions::default(),
            &[
                field(Kind::List(item), 1_000, None),
                field(Kind::List(item), 1_000, None),
            ],
        )
        .unwrap();
        let op = Operation {
            field: 0,
            method: MoveTo(1),
            limit: Some(1_000),
        };
        let (_, b) = store.verify(op, &[WORD]).unwrap();
        (b.reads, b.writes, b.ticks, b.temp_words)
    };
    assert_eq!(cost(WORD), cost(Ty::FixedStr(124)));
    assert_eq!((cost(WORD).0, cost(WORD).1), (4040, 9));
}
