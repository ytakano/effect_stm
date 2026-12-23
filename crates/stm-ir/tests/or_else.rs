use stm_ir::{
    Definitions, Type, Value,
    containers::{
        Kind, Method, Operation, Shared,
        Step::{self, *},
        Store, Ty,
    },
};

const WORD: Ty = Ty::Value(Type::U32);
const BOOL: Ty = Ty::Value(Type::Bool);

fn store() -> Store {
    Store::shared(
        Definitions::default(),
        &[
            Shared {
                kind: Kind::Value(WORD, Some(2)),
                capacity: 2,
                initial: None,
            },
            Shared {
                kind: Kind::Value(WORD, None),
                capacity: 1,
                initial: None,
            },
        ],
    )
    .unwrap()
}

fn alternative(left: Vec<Step>, right: Vec<Step>) -> Step {
    OrElse {
        left,
        right,
        output: Some(WORD),
    }
}

fn word() -> Step {
    Literal(Value::Constant(1))
}

fn read() -> Step {
    Call(
        Operation {
            field: 1,
            method: Method::Read,
            limit: None,
        },
        vec![],
    )
}

#[test]
fn neither_local_registers_nor_checked_indices_can_cross_a_branch() {
    let store = store();
    let index = || Index { field: 0, index: 0 };
    let item = || {
        Call(
            Operation {
                field: 0,
                method: Method::Read,
                limit: None,
            },
            vec![1],
        )
    };
    for program in [
        vec![
            alternative(vec![word(), Yield(0)], vec![Yield(0)]),
            Return(0),
        ],
        vec![
            alternative(vec![word(), word(), Yield(0)], vec![Retry]),
            Return(1),
        ],
        vec![
            word(),
            alternative(vec![index(), Retry], vec![item(), Yield(1)]),
            Return(1),
        ],
        vec![
            word(),
            alternative(vec![index(), item(), Retry], vec![item(), Yield(1)]),
            Return(1),
        ],
        vec![
            word(),
            alternative(vec![index(), item(), Yield(2)], vec![Retry]),
            item(),
            Return(2),
        ],
        vec![
            word(),
            index(),
            alternative(vec![item(), Yield(2)], vec![Retry]),
            Return(2),
        ],
    ] {
        assert!(
            store.verify_shared(&[], WORD, &program).is_none(),
            "{program:?}"
        );
    }
}

#[test]
fn validate_all_arm_exits_even_when_the_right_cannot_execute() {
    let store = store();
    for bad in [
        vec![],
        vec![word()],
        vec![Return(0)],
        vec![
            If {
                condition: 1,
                body: vec![Return(0)],
            },
            Yield(0),
        ],
        vec![Yield(1)],
        vec![Yield(0), Retry],
        vec![Yield(usize::MAX)],
        vec![Retry, Yield(0)],
        vec![Check(1), Yield(2)],
    ] {
        let program = [
            Param(0),
            Param(1),
            alternative(vec![Yield(0)], bad),
            Return(2),
        ];
        assert!(
            store.verify_shared(&[WORD, BOOL], WORD, &program).is_none(),
            "{program:?}"
        );
    }
    let terminal = || OrElse {
        left: vec![Retry],
        right: vec![Retry],
        output: None,
    };
    let b = store.verify_shared(&[], WORD, &[terminal()]).unwrap();
    assert_eq!(b.ticks, 3);
    assert!(
        store
            .verify_shared(&[], WORD, &[terminal(), word(), Return(1)])
            .is_none()
    );
    assert!(
        store
            .verify_shared(
                &[],
                WORD,
                &[alternative(vec![Retry], vec![Retry]), Return(0)]
            )
            .is_none()
    );
    assert!(
        store
            .verify_shared(
                &[],
                WORD,
                &[
                    word(),
                    OrElse {
                        left: vec![Yield(0)],
                        right: vec![Retry],
                        output: None
                    }
                ]
            )
            .is_none()
    );
    let explicit = Store::new(Definitions::default(), &[Kind::Var], 1).unwrap();
    assert!(
        explicit
            .verify_with_types(&[], WORD, &[terminal()])
            .is_none()
    );
}

#[test]
fn retrying_guard_inside_a_helper_reaches_the_fallback_but_abort_does_not() {
    let store = store();
    for (code, expected) in [(None, (8, 1)), (Some(1), (7, 0))] {
        let program = [
            Param(0),
            word(),
            alternative(
                vec![
                    Inline {
                        body: vec![Guard(0, code), Return(1)],
                        output: WORD,
                    },
                    Yield(2),
                ],
                vec![read(), Yield(2)],
            ),
            Return(2),
        ];
        let b = store.verify_shared(&[BOOL], WORD, &program).unwrap();
        assert_eq!((b.ticks, b.reads), expected);
    }
}
