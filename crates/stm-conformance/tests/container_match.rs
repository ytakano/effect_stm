#![forbid(unsafe_code)]

use stm::{
    Fault, Policy,
    containers::{Context, Failure},
};
use stm_backends::Tl2;
use stm_reference::containers::{Failure as ReferenceFailure, Model, Value};

macro_rules! fixture {
    ($($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const SOURCE: &str = stringify!($($dsl)*);
    };
}

fixture! {
    pub mod jobs {
        pub enum Job { Idle, Ready { key: u32, amount: i64, valid: bool } }
        pub store {
            pending: List<Job>, by_key: TreeMap<u32, Job, 4, 3>,
            last: Var<u32>, pool: Pool<4, ContainerNode>
        }
        pub transaction queue(job: Job, record: Job) -> bool {
            pending.push_back(job);
            by_key.insert(17, record)
        }
        pub transaction take(cancel: bool) -> i64 {
            let total = match pending.pop_front() {
                Job::Ready { valid, amount: prior, key } => {
                    check(valid);
                    write(last, key);
                    match by_key.get(key) {
                        Job::Idle => { retry(); }
                        Job::Ready { key: code, amount, valid: ok } => {
                            if cancel { abort(code); }
                            check(ok);
                            prior + amount
                        }
                    }
                }
                Job::Idle => { return -1i64; }
            };
            total + 1i64
        }
        pub transaction state() -> u32 { read(last) + pending.len() }
        pub transaction amount(job: Job) -> i64 {
            match job {
                Job::Idle => { 0i64 }
                Job::Ready { key, amount, valid } => { amount }
            }
        }
        pub transaction finish(job: Job) -> u32 {
            match job {
                Job::Idle => { retry(); }
                Job::Ready { key, amount, valid } => { return key; }
            }
        }
    }
}

use jobs::Job::{self, Idle, Ready};

fn value(job: Job) -> Value {
    let (tag, fields) = match job {
        Idle => (0, vec![]),
        Ready { key, amount, valid } => (
            1,
            vec![Value::U32(key), Value::I64(amount), Value::Bool(valid)],
        ),
    };
    Value::Enum { id: 0, tag, fields }
}

#[test]
fn nested_matches_consume_one_list_item_and_only_run_the_selected_arm() {
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&module.store);
    let db = jobs::Stm::<Tl2>::new();
    let mut cx = Context::<Tl2, 128, 128>::new();
    let policy = Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    macro_rules! compare {
        ($op:ident, $expected:expr $(, $arg:expr => $value:expr)*) => {{
            let tx = module.transactions.iter().find(|tx| tx.name == stringify!($op)).unwrap();
            assert_eq!(tx.program_hash(&module.store), jobs::$op::PROGRAM_HASH);
            assert_eq!(tx.bounds.ticks, jobs::$op::K);
            let report = jobs::$op::bind(&db, $($arg),*).unwrap().run(&mut cx, policy);
            assert_eq!(report.attempts, 1);
            assert_eq!(report.result, $expected);
            model.run(&tx.args, &tx.code, &[$($value),*])
        }};
    }
    let item = Ready {
        key: 17,
        amount: 1 << 39,
        valid: true,
    };
    let record = Ready {
        key: 42,
        amount: -12,
        valid: true,
    };
    assert_eq!(
        compare!(queue, Ok(true), item => value(item), record => value(record)),
        Ok(Value::Bool(true))
    );
    let fault = Fault::Aborted(42);
    assert_eq!(
        compare!(take, Err(Failure::Stm(fault)), true => Value::Bool(true)),
        Err(ReferenceFailure::Stm(fault))
    );
    assert_eq!(compare!(state, Ok(1)), Ok(Value::U32(1)));
    let total = (1 << 39) - 11;
    assert_eq!(
        compare!(take, Ok(total), false => Value::Bool(false)),
        Ok(Value::I64(total))
    );
    assert_eq!(compare!(state, Ok(17)), Ok(Value::U32(17)));
    assert_eq!(
        compare!(queue, Ok(false), Idle => value(Idle), Idle => value(Idle)),
        Ok(Value::Bool(false))
    );
    assert_eq!(
        compare!(take, Ok(-1), true => Value::Bool(true)),
        Ok(Value::I64(-1))
    );
    assert_eq!(
        compare!(take, Err(Failure::Empty), false => Value::Bool(false)),
        Err(ReferenceFailure::Empty)
    );
    assert_eq!(
        compare!(queue, Ok(false), item => value(item), Idle => value(Idle)),
        Ok(Value::Bool(false))
    );
    assert_eq!(
        compare!(take, Err(Failure::Stm(Fault::WouldBlock)), false => Value::Bool(false)),
        Err(ReferenceFailure::Stm(Fault::WouldBlock))
    );
    assert_eq!(compare!(state, Ok(18)), Ok(Value::U32(18)));
}

#[test]
fn only_dispatch_selected_steps_yield_and_return_are_charged() {
    let db = jobs::Stm::<Tl2>::new();
    let mut cx = Context::<Tl2, 16, 16>::new();
    let policy = |k| Policy::max_attempts(1).unwrap().with_instruction_budget(k);
    let item = Ready {
        key: 17,
        amount: i64::MIN,
        valid: true,
    };
    assert_eq!(jobs::amount::K, 4);
    for (job, cost, expected) in [(item, 3, i64::MIN), (Idle, 4, 0)] {
        let call = jobs::amount::bind(&db, job).unwrap();
        assert_eq!(
            call.run(&mut cx, policy(cost - 1)).result,
            Err(Failure::Stm(Fault::Budget))
        );
        assert_eq!(call.run_metered(&mut cx, policy(cost)).result, Ok(expected));
        assert_eq!(call.run(&mut cx, policy(4)).result, Ok(expected));
    }
    assert_eq!(jobs::finish::K, 2);
    for (job, expected) in [(Idle, Err(Failure::Stm(Fault::WouldBlock))), (item, Ok(17))] {
        assert_eq!(
            jobs::finish::bind(&db, job)
                .unwrap()
                .run_metered(&mut cx, policy(2))
                .result,
            expected
        );
    }
}

#[test]
fn reference_rejects_invalid_tags_and_does_not_expose_arm_registers() {
    use stm_ir::{
        Type,
        containers::{Step, Ty},
    };
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let tx = module
        .transactions
        .iter()
        .find(|t| t.name == "amount")
        .unwrap();
    let mut model = Model::new(&module.store);
    let invalid = Value::Enum {
        id: 0,
        tag: 2,
        fields: vec![],
    };
    assert_eq!(
        model.run(&tx.args, &tx.code, &[invalid]),
        Err(ReferenceFailure::Invalid)
    );
    let input = [value(Ready {
        key: 42,
        amount: -8,
        valid: true,
    })];
    // Register 2 names the amount only inside the selected arm. After the
    // join there are just two registers, the input and the chosen result.
    for (output, result) in [(Type::Bool, 1), (Type::I64, 2)] {
        let code = [
            Step::Param(0),
            Step::Match {
                subject: 0,
                id: 0,
                arms: vec![vec![Step::Retry], vec![Step::Yield(2)]],
                output: Some(Ty::Value(output)),
            },
            Step::Return(result),
        ];
        assert_eq!(
            model.run(&tx.args, &code, &input),
            Err(ReferenceFailure::Invalid)
        );
    }
    assert_eq!(model.run(&tx.args, &tx.code, &input), Ok(Value::I64(-8)));
}
