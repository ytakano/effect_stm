use stm_ir::{
    Definitions, SEGMENTED_HEADER_WORDS, StructDef, Type, TypeDef, Value,
    containers::{
        Binary, Kind, Method, Operation, Shared,
        Step::{self, *},
        Store, Ty, program_hash,
    },
};

const WORD: Ty = Ty::Value(Type::U32);
const WIDE: Ty = Ty::Value(Type::U64);
const ITEM: Ty = Ty::Value(Type::Struct(0));
const BLOCK: Ty = Ty::Array(Type::Struct(0), 256);

fn defs() -> Definitions {
    Definitions::new(vec![TypeDef::Struct(StructDef {
        name: "Item".into(),
        fields: vec![("key".into(), Type::U64), ("peer".into(), Type::U32)],
    })])
}

fn deque(ty: Ty, capacity: u32, initial: Option<u32>) -> Shared {
    Shared {
        kind: Kind::RingDeque(ty, capacity),
        capacity,
        initial,
    }
}

fn op(field: usize, method: Method) -> Operation {
    Operation {
        field,
        method,
        limit: None,
    }
}

fn read(inner: bool, field: Option<usize>) -> Method {
    Method::DequeRead { inner, field }
}

fn write(inner: bool, field: Option<usize>) -> Method {
    Method::DequeWrite { inner, field }
}

#[test]
fn unindexed_deque_keeps_the_original_layout_cost_and_hash() {
    let declarations = [deque(WORD, 16, Some(1))];
    let code = [Param(0), Call(op(0, Method::PushBack), vec![0]), Return(0)];
    let s = Store::shared(defs(), &declarations).unwrap();
    assert_eq!(s.layout(), (3, 3, 12));
    let cost = s.verify_shared(&[WORD], WORD, &code).unwrap();
    assert_eq!((cost.reads, cost.writes, cost.ticks), (42, 37, 112));
    let original = 17_846_180_281_149_546_886;
    assert_eq!(program_hash(&s, &[WORD], WORD, &code), original);
    let indexed = Store::shared_indexed(defs(), &declarations, &[0]).unwrap();
    assert_ne!(program_hash(&indexed, &[WORD], WORD, &code), original);
}

#[test]
fn only_selected_deques_reserve_the_maximum_number_of_live_ids() {
    let declarations = [
        deque(WORD, 1, Some(0)),
        deque(WORD, 16, Some(1)),
        deque(WORD, 16, Some(1)),
        deque(WORD, 1, None),
    ];
    let s = Store::shared_indexed(defs(), &declarations, &[2, 0]).unwrap();
    let layout = s
        .fields()
        .iter()
        .map(|f| (f.base, f.header, f.index_capacity()))
        .collect::<Vec<_>>();
    assert_eq!(
        layout,
        [
            (0, 6, Some(1)),
            (6, 3, None),
            (9, 8, Some(3)),
            (17, 3, None)
        ]
    );
    assert_eq!(s.layout(), (20, 7, 12));
    let large = [deque(Ty::Array(Type::U32, 512), 4096, Some(4))];
    let s = Store::shared_indexed(defs(), &large, &[0]).unwrap();
    assert_eq!(s.layout(), (4101, 4102, 516));
    let plan = s.shared_layout().unwrap();
    assert_eq!(
        (plan.per_segment, plan.segments, plan.initial_segments),
        (7, 586, 1)
    );
}

#[test]
fn reject_invalid_index_requests_and_overflow_including_the_final_pool() {
    let d = deque(WORD, 1, Some(0));
    for declaration in [
        deque(WORD, 1, None),
        Shared {
            kind: Kind::RingQueue(WORD, 1),
            ..d
        },
        Shared {
            kind: Kind::List(WORD),
            ..d
        },
        deque(BLOCK, u32::MAX, Some(0)),
    ] {
        assert!(Store::shared_indexed(defs(), &[declaration], &[0]).is_none());
    }
    assert!(Store::shared_indexed(defs(), &[d], &[usize::MAX]).is_none());
    // Without an index the last cell just fits. A one-slot ring adds three words.
    let n = u32::MAX - 3 - SEGMENTED_HEADER_WORDS - 8;
    let full = [
        Shared {
            kind: Kind::Value(WORD, Some(n)),
            capacity: n,
            initial: None,
        },
        d,
    ];
    assert!(Store::shared(defs(), &full).is_some());
    assert!(Store::shared_indexed(defs(), &full, &[1]).is_none());
}

#[test]
fn preliminary_checks_accept_unplaced_indices_but_cannot_authorize_emission() {
    let declarations = [deque(BLOCK, 2, Some(0)), deque(BLOCK, 2, Some(0))];
    let preliminary = Store::shared(defs(), &declarations).unwrap();
    let placed = Store::shared_indexed(defs(), &declarations, &[1]).unwrap();
    let load = op(1, read(true, Some(1)));
    assert_eq!(preliminary.logical_result(load, &[WORD, WORD]), Some(WORD));
    assert_eq!(preliminary.logical_result(load, &[WORD, WIDE]), None);
    let code = |id, outer| {
        [
            Literal(Value::Constant(outer)),
            Call(op(id, read(true, Some(1))), vec![0, 0]),
            Return(1),
        ]
    };
    assert!(preliminary.check_logical(&[], WORD, &code(1, 1)).is_ok());
    assert!(preliminary.check_logical(&[], WORD, &code(1, 2)).is_err());
    assert!(
        preliminary
            .check_for_emission(&[], WORD, &code(1, 1))
            .is_err()
    );
    assert!(placed.verify_shared(&[], WORD, &code(0, 1)).is_none());
    let cost = placed.verify_shared(&[], WORD, &code(1, 1)).unwrap();
    assert_eq!((cost.reads, cost.writes, cost.ticks), (8, 0, 15));
}

#[test]
fn indexed_lookup_charges_at_most_two_resolutions_and_only_the_requested_width() {
    let s = Store::shared_indexed(
        defs(),
        &[deque(BLOCK, 4096, Some(0)), deque(ITEM, 128, Some(2))],
        &[0, 1],
    )
    .unwrap();
    for (id, inner, field, target, width, metadata, steps) in [
        (0, true, Some(1), WORD, 1, 6, 4),
        (0, false, None, BLOCK, 768, 6, 4),
        (1, false, Some(0), WIDE, 2, 14, 12),
        (1, false, None, ITEM, 3, 14, 12),
    ] {
        let mut args = vec![WORD; 1 + usize::from(inner)];
        let (ty, r) = s.verify(op(id, read(inner, field)), &args).unwrap();
        assert_eq!((ty, r.reads, r.writes), (target, metadata + width, 0));
        args.push(target);
        let (ty, w) = s.verify(op(id, write(inner, field)), &args).unwrap();
        assert_eq!((ty, w.reads, w.writes), (Ty::Unit, metadata, width));
        for b in [r, w] {
            assert_eq!(b.ticks, metadata + width + steps + 1 + u32::from(inner));
            assert_eq!(b.temp_words, 4 * width + 128);
        }
    }
    let connect = [
        Param(0),
        Param(1),
        Call(op(0, write(true, Some(1))), vec![0, 0, 1]),
        Call(op(0, write(true, Some(1))), vec![1, 1, 0]),
        Return(0),
    ];
    let b = s.verify_shared(&[WORD, WORD], WORD, &connect).unwrap();
    assert_eq!((b.reads, b.writes, b.ticks), (13, 2, 27));
}

#[test]
fn moves_charge_the_index_at_each_modified_endpoint() {
    use Method::*;
    let s = Store::shared_indexed(defs(), &[deque(WORD, 16, Some(0)); 3], &[1, 2]).unwrap();
    let cost = |id, method, args: &[Ty]| {
        let b = s.verify(op(id, method), args).unwrap().1;
        (b.reads, b.writes, b.ticks)
    };
    for method in [Len, PeekFront, PeekBack] {
        assert_eq!(cost(0, method, &[]), cost(1, method, &[]));
    }
    for method in [PushFront, PushBack, PopFront, PopBack] {
        let args = if matches!(method, PushFront | PushBack) {
            &[WORD][..]
        } else {
            &[]
        };
        assert_eq!(cost(0, method, args), (41, 37, 111));
        assert_eq!(cost(1, method, args), (44, 40, 120));
    }
    assert_eq!(cost(0, MoveTo(1), &[]), (85, 77, 231));
    assert_eq!(cost(1, MoveTo(0), &[]), (85, 77, 231));
    assert_eq!(cost(1, MoveTo(2), &[]), (88, 80, 240));
}

#[test]
fn transfer_cost_and_encoded_offsets_follow_the_selected_value() {
    let s = Store::shared(defs(), &[deque(BLOCK, 2, None), deque(ITEM, 2, None)]).unwrap();
    for (id, inner, field, target, stride, offset, words) in [
        (0, false, None, BLOCK, 0, 0, 768),
        (0, true, None, ITEM, 3, 0, 3),
        (0, true, Some(0), WIDE, 3, 0, 2),
        (0, true, Some(1), WORD, 3, 2, 1),
        (1, false, None, ITEM, 0, 0, 3),
        (1, false, Some(1), WORD, 0, 2, 1),
    ] {
        let mut args = vec![WORD; 1 + usize::from(inner)];
        let load = op(id, read(inner, field));
        assert_eq!(s.deque_target(load), Some((target, stride, offset)));
        let (ty, r) = s.verify(load, &args).unwrap();
        assert_eq!((ty, r.reads, r.writes), (target, 2 + words, 0));
        let store = op(id, write(inner, field));
        args.push(target);
        let (ty, w) = s.verify(store, &args).unwrap();
        assert_eq!((ty, w.reads, w.writes), (Ty::Unit, 2, words));
        for b in [r, w] {
            assert_eq!(b.ticks, 6 + u32::from(inner) + words);
            assert_eq!(b.temp_words, 4 * words + 128);
        }
    }
}

#[test]
fn malformed_signatures_cannot_expose_physical_slots() {
    let queue = |initial| Shared {
        kind: Kind::RingQueue(WORD, 2),
        capacity: 2,
        initial,
    };
    let s = Store::shared(
        defs(),
        &[
            deque(BLOCK, 2, None),
            deque(WORD, 2, None),
            deque(WORD, 2, Some(0)),
            queue(None),
            queue(Some(0)),
            Shared {
                kind: Kind::List(WORD),
                capacity: 2,
                initial: None,
            },
        ],
    )
    .unwrap();
    let load = op(0, read(true, Some(1)));
    let store = op(0, write(true, Some(1)));
    for args in [
        &[][..],
        &[WORD],
        &[WIDE, WORD],
        &[WORD, WIDE],
        &[WORD, WORD, WORD],
    ] {
        assert!(s.verify(load, args).is_none());
    }
    for args in [
        &[WORD, WORD][..],
        &[WORD, WORD, WIDE],
        &[WORD, WIDE, WORD],
        &[WORD; 4],
    ] {
        assert!(s.verify(store, args).is_none());
    }
    assert!(
        s.verify(
            Operation {
                limit: Some(0),
                ..load
            },
            &[WORD, WORD]
        )
        .is_none()
    );
    assert!(s.verify(op(0, read(false, Some(1))), &[WORD]).is_none());
    assert!(
        s.verify(op(0, read(true, Some(usize::MAX))), &[WORD, WORD])
            .is_none()
    );
    assert!(s.verify(op(1, read(true, None)), &[WORD, WORD]).is_none());
    assert!(s.verify(op(1, read(false, Some(0))), &[WORD]).is_none());
    for id in [2, 3, 4, 5, usize::MAX] {
        assert!(s.verify(op(id, read(false, None)), &[WORD]).is_none());
        assert!(
            s.verify(op(id, write(false, None)), &[WORD, WORD])
                .is_none()
        );
    }
    let explicit = Store::new(defs(), &[Kind::RingDeque(WORD, 2)], 0).unwrap();
    assert!(explicit.verify(op(0, read(false, None)), &[WORD]).is_none());
}

#[test]
fn both_indices_are_checked_after_constant_folding_even_for_writes() {
    let s = Store::shared(defs(), &[deque(BLOCK, 2, None)]).unwrap();
    let lit = |n| Literal(Value::Constant(n));
    for (method, args) in [
        (read(true, Some(1)), vec![2, 3]),
        (write(true, Some(1)), vec![2, 3, 0]),
    ] {
        let valid = |outer, inner| {
            let code = [
                lit(1),
                lit(outer),
                Step::Binary(Binary::Add, 0, 1),
                Inline {
                    body: vec![lit(inner), Return(3)],
                    output: WORD,
                },
                Call(op(0, method), args.clone()),
                Return(0),
            ];
            s.verify_shared(&[], WORD, &code).is_some()
        };
        assert!(valid(0, 255));
        assert!(!valid(1, 255));
        assert!(!valid(0, 256));
        assert!(valid(u32::MAX, 255)); // Overflow remains an executable fault.
    }
    let code = |method| [Param(0), Call(op(0, method), vec![0, 0]), Return(0)];
    let hash = |field| {
        let code = code(read(true, Some(field)));
        s.verify_shared(&[WORD], WORD, &code).unwrap();
        program_hash(&s, &[WORD], WORD, &code)
    };
    assert_ne!(hash(0), hash(1));
    let invalid = [
        Param(0),
        Index { field: 0, index: 0 },
        Call(op(0, read(false, None)), vec![1]),
        Return(0),
    ];
    assert!(s.verify_shared(&[WORD], WORD, &invalid).is_none());
}
