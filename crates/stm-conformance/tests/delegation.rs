//! Compare generated fixed shared calls with direct execution and the
//! independent logical interpreter, including outcomes after rollback.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;

use stm::dispatch::SharedError;
use stm::{Backend, BranchWrites, Error, Fault, Policy, containers::Failure};
use stm_compiler::containers::compile;
use stm_delegation::{Role, Runtime};
use stm_reference::containers::{Failure as RefFailure, Model, Value};

macro_rules! fixture {
    ($($source:tt)*) => {
        stm::stm_module! { $($source)* }
        const SOURCE: &str = stringify!($($source)*);
    };
}

fixture! {
    pub mod ledger {
        pub shared {
            accounts: [u32; 2] = [1000, 500],
            completed: u32 = 0,
            audit: Queue<u32, 1>,
        }

        fn debit(source: u32, amount: u32) -> u32 {
            let old = read(accounts[source]);
            if old < amount { abort(2); }
            let next = old - amount;
            write(accounts[source], next);
            next
        }

        pub transaction transfer(index: u32, amount: u32, mode: u32) -> u32 {
            let next = debit(index, amount);
            let dest = 1 - index;
            write(accounts[dest], read(accounts[dest]) + amount);
            write(completed, read(completed) + 1);
            if mode == 1 { abort(17); }
            if mode == 2 { retry(); }
            check(mode != 3);
            if mode == 4 { audit.push_back(amount); }
            next
        }

        pub transaction take() -> u32 { audit.pop_front() }
        pub transaction balanced() -> bool { read(accounts[0]) + read(accounts[1]) == 1500 }
        pub transaction choose(ready: bool) -> u64 {
            or_else({
                write(completed, 99);
                check(ready);
                77u64
            }, { cast::<u64>(read(completed)) })
        }
    }
}

fn check<B: Backend>()
where
    for<'a> B::Tx<'a, { ledger::FIXED_CELLS }, { ledger::READ_BOUND }, { ledger::WRITE_BOUND }>:
        BranchWrites,
{
    use ledger::*;
    let direct = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    let db = Stm::<B>::new().unwrap();
    let module = compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&module.store)
        .with_initial(vec![
            vec![Value::U32(1000), Value::U32(500)],
            vec![Value::U32(0)],
        ])
        .unwrap();

    {
        let runtime = Runtime::builder(&db).max_attempts(16).build().unwrap();
        let mut worker = runtime.worker().unwrap();
        assert_eq!(
            worker
                .run_report(balanced::bind(&direct).unwrap())
                .unwrap_err(),
            Error::ForeignStore
        );
        macro_rules! compare {
            ($name:ident -> $ty:ident, $expected:expr $(, $kind:ident($input:expr))*) => {{
                let tx = module.transactions.iter().find(|tx| tx.name == stringify!($name)).unwrap();
                let inputs = [$(Value::$kind($input)),*];
                let expected = $expected;
                let logical = model.run(&tx.args, &tx.code, &inputs);
                assert_eq!(logical,expected.map(Value::$ty).map_err(|e| match e {
                    Failure::Stm(f) => RefFailure::Stm(f),
                    Failure::Full => RefFailure::Full,
                    Failure::Empty => RefFailure::Empty,
                    other => panic!("unexpected error {other:?}"),
                }));
                let policy = Policy::max_attempts(16).unwrap();
                let a = $name::bind(&direct,$($input),*).unwrap().run(&mut cx, policy);
                assert_eq!(a.result, expected);
                let (b, role) = worker.run_report($name::bind(&db,$($input),*).unwrap()).unwrap();
                assert_eq!(role, Role::Solo);
                assert_eq!((a.attempts, a.conflicts), (1, 0));
                assert_eq!((b.attempts, b.conflicts), (1, 0));
                assert_eq!(b.result, expected.map_err(|e| match e {
                    Failure::Stm(Fault::WouldBlock) => SharedError::Stm(Error::WouldBlock),
                    Failure::Stm(Fault::Aborted(n)) => SharedError::Stm(Error::Aborted(n)),
                    Failure::Stm(Fault::OutOfBounds) => SharedError::Stm(Error::OutOfBounds),
                    other => SharedError::Container(other),
                }));
            }};
        }
        compare!(balanced -> Bool, Ok(true));
        compare!(transfer -> U32, Ok(900), U32(0), U32(100), U32(4));
        compare!(transfer -> U32, Err(Failure::Full), U32(0), U32(100), U32(4));
        for (mode, fault) in [
            (1, Fault::Aborted(17)),
            (2, Fault::WouldBlock),
            (3, Fault::WouldBlock),
        ] {
            compare!(transfer -> U32, Err(Failure::Stm(fault)), U32(0), U32(100), U32(mode));
        }
        compare!(transfer -> U32, Err(Failure::Stm(Fault::Aborted(2))), U32(0), U32(901), U32(0));
        compare!(transfer -> U32, Err(Failure::Stm(Fault::OutOfBounds)), U32(u32::MAX), U32(1), U32(0));
        compare!(take -> U32, Ok(100));
        compare!(take -> U32, Err(Failure::Empty));
        compare!(transfer -> U32, Ok(550), U32(1), U32(50), U32(0));
        compare!(choose -> U64, Ok(2), Bool(false));
        compare!(balanced -> Bool, Ok(true));
    }
    for values in [db.into_values(), direct.into_values()] {
        assert_eq!((values.accounts, values.completed), ([950, 550], 2));
        assert_eq!(values.audit().count(), 0);
    }
}

#[test]
fn composed_requests_and_rollback_match_direct_and_reference() {
    backends::for_backends!(fixed B => check::<B>());
}

stm::stm_module! {
    pub mod maintenance {
        pub shared { left: u32 = 10, right: u32 = 20 }
        pub transaction transfer() -> u32 {
            let next = read(left) - 1;
            write(left, next);
            write(right, read(right) + 1);
            next
        }
        pub transaction observe() -> u32 { read(left) * 100 + read(right) }
    }
}

#[test]
fn exhaustion_is_terminal_until_exclusive_rebase_and_new_registration() {
    use maintenance::*;
    use stm_backends::model::{self, Observer, Step};
    struct TwoUpdates;
    impl Observer for TwoUpdates {
        const COUNTER_LIMIT: u64 = 4;
        fn step(_: Step) {}
    }

    fn cycle<B: stm::Rebase>() {
        let mut db = Stm::<B>::new().unwrap();
        for first in [10, 8] {
            {
                let rt = Runtime::builder(&db).max_attempts(8).build().unwrap();
                let mut worker = rt.worker().unwrap();
                for n in [first - 1, first - 2] {
                    assert_eq!(worker.run(transfer::bind(&db).unwrap()), Ok(n));
                }
                let (report, role) = worker.run_report(transfer::bind(&db).unwrap()).unwrap();
                assert_eq!(
                    report.result,
                    Err(SharedError::Stm(Error::VersionExhausted))
                );
                assert_eq!(
                    (report.attempts, report.conflicts, role),
                    (1, 0, Role::Solo)
                );
                let n = first - 2;
                assert_eq!(
                    worker.run(observe::bind(&db).unwrap()),
                    Ok(n * 100 + 30 - n)
                );
            }
            db.rebase().unwrap();
        }
        let values = db.into_values();
        assert_eq!((values.left, values.right), (6, 24));
    }
    cycle::<model::SsStm<TwoUpdates>>();
    cycle::<model::SsStmBase<TwoUpdates>>();
    #[cfg(feature = "version64")]
    {
        cycle::<model::SsStmWide<TwoUpdates>>();
        cycle::<model::SsStmBaseWide<TwoUpdates>>();
    }
}
