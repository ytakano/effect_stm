use stm_ir::{
    Definitions, StructDef, Type,
    containers::{Kind, Method, Operation, Store, Ty},
};

const WORD: Ty = Ty::Value(Type::U32);

#[test]
fn raw_layout_cannot_forge_value_types_or_reserve_overlapping_slots() {
    for t in [
        Ty::Unit,
        Ty::Value(Type::Slot(0)),
        Ty::Value(Type::Ref(0)),
        Ty::Value(Type::Struct(0)),
        Ty::Value(Type::Enum(0)),
        Ty::FixedStr(125),
    ] {
        assert!(Store::new(Definitions::default(), &[Kind::List(t)], 1).is_none());
    }
    let invalid = Definitions::from(vec![StructDef {
        name: "Payload".into(),
        fields: vec![("ptr".into(), Type::Ref(0))],
    }]);
    assert!(Store::new(invalid, &[Kind::List(Ty::Value(Type::Struct(0)))], 1).is_none());
    let huge = Kind::RingQueue(WORD, u32::MAX / 2);
    assert!(Store::new(Definitions::default(), &[huge, huge], 0).is_none());
}

#[test]
fn raw_operations_require_the_exact_target_signature_and_limit() {
    let store = Store::new(
        Definitions::default(),
        &[
            Kind::RingQueue(WORD, 4),
            Kind::RingDeque(WORD, 2),
            Kind::List(WORD),
            Kind::List(WORD),
            Kind::Tree(WORD, None, 8, 3),
        ],
        16,
    )
    .unwrap();
    let verify = |field, method, limit, args: &[Ty]| {
        store
            .verify(
                Operation {
                    field,
                    method,
                    limit,
                },
                args,
            )
            .map(|(t, _)| t)
    };
    use Method::*;
    assert_eq!(verify(usize::MAX, Len, None, &[]), None);
    assert_eq!(verify(0, MoveTo(usize::MAX), None, &[]), None);
    assert_eq!(verify(0, MoveTo(0), None, &[]), None);
    assert_eq!(verify(0, MoveTo(1), None, &[]), Some(Ty::Unit));
    assert_eq!(verify(0, MoveTo(1), Some(0), &[]), None);
    assert_eq!(verify(0, MoveTo(2), None, &[]), None);
    assert_eq!(verify(2, MoveTo(3), None, &[WORD]), None);
    assert_eq!(verify(2, MoveTo(3), Some(1), &[WORD]), Some(Ty::Unit));
    assert_eq!(verify(2, At, Some(u32::MAX), &[WORD]), None);
    assert_eq!(verify(4, Insert, None, &[WORD, Ty::Unit]), None);
    assert_eq!(
        verify(4, Insert, None, &[WORD]),
        Some(Ty::Value(Type::Bool))
    );
    assert_eq!(verify(4, RangeAt, Some(0), &[WORD; 3]), Some(WORD));
    assert_eq!(verify(4, RangeAt, None, &[WORD; 4]), None);
}
