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
