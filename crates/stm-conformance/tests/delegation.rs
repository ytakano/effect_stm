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
        let runtime = Runtime::builder(&db)
            .max_attempts(16)
            .yield_hook(std::thread::yield_now)
            .build()
            .unwrap();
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
                let rt = Runtime::builder(&db)
                    .max_attempts(8)
                    .yield_hook(std::thread::yield_now)
                    .build()
                    .unwrap();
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
    #[cfg(feature = "version32")]
    {
        cycle::<stm_backends::v32::model::SsStm<TwoUpdates>>();
        cycle::<stm_backends::v32::model::SsStmBase<TwoUpdates>>();
    }
}

stm::stm_module! {
    pub mod journal {
        pub shared {
            count: u32 = 0,
            #[growable]
            items: List<u32, 65>,
        }
        pub transaction append(value: u32) -> u32 {
            write(count, read(count) + 1);
            items.push_back(value);
            read(count)
        }
        pub transaction current() -> u32 { read(count) }
    }
}

#[test]
fn growth_is_explicit_and_foreign_requests_never_allocate() {
    use journal::*;
    use stm::dispatch::GrowableError;
    use stm_host::{GrowthPolicy, GrowthStatus, Host, Manager};

    fn check<B: stm::spi::SegmentedBackend>() {
        let build = || {
            let b = Stm::<B>::hosted(Host);
            let budget = b.maximum_bytes().unwrap();
            b.budget(budget).new().unwrap()
        };
        let db = build();
        let other = build();
        {
            let rt = Runtime::builder(&db)
                .max_attempts(8)
                .yield_hook(std::thread::yield_now)
                .build()
                .unwrap();
            let mut worker = rt.worker().unwrap();
            let mut manager = Manager::<B>::new(Policy::max_attempts(8).unwrap()).unwrap();
            let growth = GrowthPolicy {
                max_additions: 1,
                max_resubmissions: 1,
            };
            assert!(matches!(
                worker.run_with_growth(append::bind(&other, 1).unwrap(), &mut manager, growth),
                Err(Error::ForeignStore)
            ));
            let err = worker.run(append::bind(&db, 2).unwrap()).unwrap_err();
            let GrowableError::PoolExhausted(shortage) = err else {
                panic!("{err:?}")
            };
            assert!(matches!(
                stm::SegmentedError::from(shortage),
                stm::SegmentedError::PoolExhausted { required: 1, .. }
            ));
            assert_eq!(worker.run(current::bind(&db).unwrap()), Ok(0));
            assert_eq!(db.management().storage_info().unwrap().published, 0);
            assert_eq!(other.management().storage_info().unwrap().published, 0);
            let run = worker
                .run_with_growth(append::bind(&db, 3).unwrap(), &mut manager, growth)
                .unwrap();
            assert!(matches!(run.status, GrowthStatus::Complete));
            assert_eq!((run.user.result, run.user.role), (Ok(1), Role::Solo));
            assert_eq!((run.additions, run.resubmissions), (1, 1));
            // DCTL and DCOTL can conflict on the manager's first publication.
            let policy = Policy::max_attempts(8).unwrap();
            let direct = stm_host::run_with_growth(
                append::bind(&other, 3).unwrap(),
                &mut Context::<B>::new(),
                policy,
                &mut Manager::<B>::new(policy).unwrap(),
                growth,
            );
            assert_eq!(direct.user.result, Ok(1));
            assert_eq!(run.user_counts, direct.user_counts);
            assert_eq!(run.management_counts, direct.management_counts);
            assert_eq!(worker.run(append::bind(&db, 4).unwrap()), Ok(2));
        }
        let values = db.into_values().unwrap();
        assert_eq!(values.count, 2);
        assert!(values.items().eq([3, 4]));
    }
    backends::for_backends!(segmented B => check::<B>());
}

#[test]
fn single_key_growth_preserves_waiter_closure_and_avoids_spurious_allocation() {
    use journal::*;
    use stm::dispatch::GrowableError;
    use stm_backends::SsStm;
    use stm_delegation::SingleKeyDelegation;
    use stm_host::{GrowthPolicy, GrowthStatus, Host, HostWaitPort, Manager};
    let builder = Stm::<SsStm>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let db = builder
        .budget(budget)
        .new()
        .unwrap()
        .with_waiters::<1, _>(HostWaitPort::new());
    {
        let runtime = Runtime::builder(&db)
            .max_attempts(3)
            .yield_hook(std::thread::yield_now)
            .delegation(SingleKeyDelegation)
            .build()
            .unwrap();
        let mut worker = runtime.worker().unwrap();
        let mut manager = Manager::<SsStm>::new(Policy::max_attempts(3).unwrap()).unwrap();
        let growth = GrowthPolicy {
            max_additions: 1,
            max_resubmissions: 1,
        };
        let run = worker
            .run_with_growth(append::bind(&db, 42).unwrap(), &mut manager, growth)
            .unwrap();
        assert!(matches!(run.status, GrowthStatus::Complete));
        assert_eq!((run.user.result, run.additions), (Ok(1), 1));
        db.close_waiters();
        let stopped = worker
            .run_with_growth(append::bind(&db, 43).unwrap(), &mut manager, growth)
            .unwrap();
        assert_eq!(
            stopped.user.result,
            Err(GrowableError::Shared(SharedError::Stm(Error::WouldBlock)))
        );
        assert_eq!(
            (
                stopped.user_counts.attempts,
                stopped.management_counts.attempts
            ),
            (0, 0)
        );
    }
    let image = db.into_values().unwrap();
    assert_eq!(image.count, 1);
    assert!(image.items().eq([42]));
}

#[test]
fn ss_stm_second_segment_preserves_mailboxes_and_survives_rebase() {
    use journal::*;
    use stm_backends::SsStm;
    use stm_host::{GrowthPolicy, GrowthStatus, Host, Manager};
    let builder = Stm::<SsStm>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let mut db = builder.budget(budget).new().unwrap();
    {
        let runtime = Runtime::builder(&db)
            .max_attempts(3)
            .yield_hook(std::thread::yield_now)
            .instruction_budget(append::K)
            .build()
            .unwrap();
        let mut worker = runtime.worker().unwrap();
        let bytes = runtime.allocated_bytes();
        let mut manager = Manager::<SsStm>::new(Policy::max_attempts(3).unwrap()).unwrap();
        let growth = GrowthPolicy {
            max_additions: 1,
            max_resubmissions: 1,
        };
        for id in 1..=65 {
            let run = worker
                .run_with_growth(append::bind(&db, id).unwrap(), &mut manager, growth)
                .unwrap();
            assert!(matches!(run.status, GrowthStatus::Complete));
            assert_eq!(run.user.result, Ok(id));
            let added = u32::from(id == 1 || id == 65);
            assert_eq!((run.additions, run.resubmissions), (added, added));
            assert_eq!(runtime.allocated_bytes(), bytes);
        }
    }
    db.rebase().unwrap();
    {
        let rt = Runtime::builder(&db)
            .max_attempts(3)
            .yield_hook(std::thread::yield_now)
            .build()
            .unwrap();
        assert_eq!(
            rt.worker().unwrap().run(current::bind(&db).unwrap()),
            Ok(65)
        );
    }
    let values = db.into_values().unwrap();
    assert!(values.items().eq(1..=65));
}
