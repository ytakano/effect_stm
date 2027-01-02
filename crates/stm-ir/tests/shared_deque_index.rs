use stm_ir::{
    Definitions, StructDef, Type, TypeDef, Value,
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
