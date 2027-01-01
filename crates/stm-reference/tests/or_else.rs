use stm_ir::{
    Definitions, Type, Value as Literal,
    containers::{
        Binary, Kind,
        Method::{self, *},
        Operation, Shared, Step, Store, Ty,
    },
};
use stm_reference::containers::{
    BranchEvent::{self, *},
    Failure as Error, Model, Observer,
    Value::{self, Bool, U32},
};
use stm_spi::{BodyExit, Fault};

const WORD: Ty = Ty::Value(Type::U32);
const BOOL: Ty = Ty::Value(Type::Bool);

fn schema() -> Store {
    let fixed = |kind| Shared {
        kind,
        capacity: 1,
        initial: None,
    };
    let word = || fixed(Kind::Value(WORD, None));
    Store::shared(
        Definitions::default(),
        &[
            word(),
            word(),
            word(),
            fixed(Kind::Value(BOOL, None)),
            fixed(Kind::RingQueue(WORD, 1)),
        ],
    )
    .unwrap()
}

fn model(store: &Store, ready: bool) -> Model<'_> {
    Model::new(store)
        .with_initial(vec![
            vec![U32(1)],
            vec![U32(5)],
            vec![U32(9)],
            vec![Bool(ready)],
        ])
        .unwrap()
}

fn word(n: u32) -> Step {
    Step::Literal(Literal::Constant(n))
}

fn call(field: usize, method: Method, args: &[usize]) -> Step {
    Step::Call(
        Operation {
            field,
            method,
            limit: None,
        },
        args.to_vec(),
    )
}

fn read(field: usize) -> Step {
    call(field, Read, &[])
}

fn write(field: usize, reg: usize) -> Step {
    call(field, Write, &[reg])
}

fn choice(left: Vec<Step>, right: Vec<Step>) -> Step {
    Step::OrElse {
        left,
        right,
        output: Some(WORD),
    }
}

struct Trace {
    remaining: u32,
    events: Vec<BranchEvent>,
    reads: Vec<(usize, Value)>,
}

impl Trace {
    fn new(remaining: u32) -> Self {
        Self {
            remaining,
            events: vec![],
            reads: vec![],
        }
    }
}

impl Observer for Trace {
    fn branch(&mut self, event: BranchEvent) {
        self.events.push(event);
    }

    fn tick(&mut self) -> Result<(), Error> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or(Error::Stm(Fault::Budget))?;
        Ok(())
    }

    fn operation(
        &mut self,
        _: &Store,
        op: Operation,
        _: &[&Value],
        logical: &Result<Value, Error>,
    ) -> Result<(), Error> {
        // Scalar reads/writes in these tests charge one additional cell tick.
        if matches!(op.method, Read | Write) {
            self.tick()?;
        }
        if op.method == Read
            && let Ok(value) = logical
        {
            self.reads.push((op.field, value.clone()));
        }
        Ok(())
    }
}

#[test]
fn exact_budget_and_each_cut_preserve_the_observations_before_the_failure() {
    let store = schema();
    let program = [
        choice(
            vec![read(3), Step::Check(0), word(1), Step::Yield(2)],
            vec![read(2), Step::Yield(0)],
        ),
        Step::Return(0),
    ];
    assert_eq!(store.verify_shared(&[], WORD, &program).unwrap().ticks, 8);
    for (ready, k, expected, events) in [
        (true, 7, U32(1), vec![Enter, SelectLeft]),
        (false, 8, U32(9), vec![Enter, RestoreLeft, SelectRight]),
    ] {
        let mut model = model(&store, ready);
        for budget in 0..=k {
            let mut trace = Trace::new(budget);
            let result = model.run_observed(&[], &program, &[], &mut trace);
            assert_eq!(trace.remaining, 0);
            if budget < k {
                assert_eq!(result, Err(Error::Stm(Fault::Budget)));
            } else {
                assert_eq!(result, Ok(expected.clone()));
                assert_eq!(trace.events, events);
            }
            let mut reads = vec![];
            if budget >= 3 {
                reads.push((3, Bool(ready)));
            }
            if !ready && budget >= 6 {
                reads.push((2, U32(9)));
            }
            assert_eq!(trace.reads, reads);
        }
    }
}

#[test]
fn nested_restores_keep_the_prefix_overwrite_and_every_read() {
    let store = schema();
    for both_retry in [false, true] {
        let mut model = model(&store, true);
        let mut outer = vec![
            word(20),
            write(0, 2),
            word(30),
            write(1, 4),
            Step::OrElse {
                left: vec![read(2), Step::Retry],
                right: vec![
                    read(3),
                    write(0, 4),
                    if both_retry {
                        Step::Retry
                    } else {
                        Step::Yield(4)
                    },
                ],
                output: (!both_retry).then_some(WORD),
            },
        ];
        if !both_retry {
            outer.extend([
                Step::Inline {
                    body: vec![Step::Retry],
                    output: WORD,
                },
                Step::Yield(7),
            ]);
        }
        let program = [
            word(10),
            write(0, 0),
            choice(
                outer,
                vec![
                    read(0),
                    read(1),
                    Step::Binary(Binary::Add, 2, 3),
                    Step::Yield(4),
                ],
            ),
            Step::Return(2),
        ];
        let k = store.verify_shared(&[], WORD, &program).unwrap().ticks;
        let mut trace = Trace::new(k);
        assert_eq!(
            model.run_observed(&[], &program, &[], &mut trace),
            Ok(U32(15))
        );
        assert_eq!(trace.remaining, 0);
        let inner = if both_retry {
            RestoreRight
        } else {
            SelectRight
        };
        assert_eq!(
            trace.events,
            [Enter, Enter, RestoreLeft, inner, RestoreLeft, SelectRight]
        );
        assert_eq!(
            trace.reads,
            [(2, U32(9)), (3, Bool(true)), (0, U32(10)), (1, U32(5))]
        );
        for (field, n) in [(0, 10), (1, 5)] {
            assert_eq!(
                model.run(&[], &[read(field), Step::Return(0)], &[]),
                Ok(U32(n))
            );
        }
    }
}

#[test]
fn each_choice_restores_its_own_entry_even_when_a_helper_retries() {
    let store = schema();
    let mut model = model(&store, true);
    let init = |local, value| Step::LocalInit {
        local,
        ty: WORD,
        value,
    };
    let set = |local, value| Step::LocalWrite {
        local,
        field: None,
        value,
    };
    let get = || Step::LocalRead {
        local: 0,
        field: None,
    };
    let retry = Step::Inline {
        body: vec![word(123), init(0, 6), init(1, 6), set(1, 6), Step::Retry],
        output: WORD,
    };
    let inner = choice(
        vec![word(99), set(0, 4), retry, Step::Yield(4)],
        vec![
            get(),
            Step::Binary(Binary::Ne, 2, 4),
            Step::Guard(5, Some(2)),
            Step::Yield(4),
        ],
    );
    let program = [
        word(7),
        init(0, 0),
        choice(
            vec![word(20), set(0, 2), inner, Step::Retry],
            vec![get(), Step::Yield(2)],
        ),
        Step::Return(2),
    ];
    let k = store.verify_shared(&[], WORD, &program).unwrap().ticks;
    // Two choices each reserve three ticks for the same one-word variable.
    assert_eq!(k, 1 + 4 + 1 + 4 + 4 + 3 + 1 + 1 + 1);
    for budget in 0..=k {
        let mut trace = Trace::new(budget);
        let result = model.run_observed(&[], &program, &[], &mut trace);
        if budget < k {
            assert_eq!(result, Err(Error::Stm(Fault::Budget)));
        } else {
            assert_eq!(result, Ok(U32(7)));
            assert_eq!(
                trace.events,
                [
                    Enter,
                    Enter,
                    RestoreLeft,
                    SelectRight,
                    RestoreLeft,
                    SelectRight
                ]
            );
        }
        assert_eq!(trace.remaining, 0);
        if budget < 5 {
            assert!(trace.events.is_empty());
        }
    }
}

#[test]
fn helper_return_is_local_and_post_selection_retry_does_not_reopen_the_choice() {
    let store = schema();
    let mut model = model(&store, true);
    let program = [
        choice(
            vec![
                Step::Inline {
                    body: vec![read(2), Step::Return(0)],
                    output: WORD,
                },
                Step::Yield(0),
            ],
            vec![read(1), Step::Yield(0)],
        ),
        write(0, 0),
        Step::Retry,
    ];
    let mut trace = Trace::new(store.verify_shared(&[], WORD, &program).unwrap().ticks);
    assert_eq!(
        model.run_body(&[], &program, &[], &mut trace),
        Err(BodyExit::Retry)
    );
    assert_eq!(trace.events, [Enter, SelectLeft]);
    assert_eq!(trace.reads, [(2, U32(9))]);
    assert_eq!(model.run(&[], &[read(0), Step::Return(0)], &[]), Ok(U32(1)));
}

#[test]
fn ordinary_failure_in_either_branch_aborts_the_whole_attempt() {
    let store = schema();
    let mut model = model(&store, true);
    for (left, right, error, events) in [
        (
            vec![call(4, PopFront, &[]), Step::Yield(2)],
            vec![Step::Yield(0)],
            Error::Empty,
            vec![Enter, Failure],
        ),
        (
            vec![Step::Abort(0)],
            vec![Step::Yield(0)],
            Error::Stm(Fault::Aborted(7)),
            vec![Enter, Failure],
        ),
        (
            vec![Step::Retry],
            vec![word(0), Step::Binary(Binary::Div, 0, 2), Step::Yield(3)],
            Error::Stm(Fault::Arithmetic),
            vec![Enter, RestoreLeft, Failure],
        ),
    ] {
        let program = [word(7), write(0, 0), choice(left, right), Step::Return(2)];
        let mut trace = Trace::new(store.verify_shared(&[], WORD, &program).unwrap().ticks);
        assert_eq!(
            model.run_body(&[], &program, &[], &mut trace),
            Err(BodyExit::Failure(error))
        );
        assert_eq!(trace.events, events);
        assert_eq!(model.run(&[], &[read(0), Step::Return(0)], &[]), Ok(U32(1)));
    }
}
