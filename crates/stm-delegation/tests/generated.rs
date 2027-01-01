//! Compare the generated direct and host execution paths at the same limits.
#![forbid(unsafe_code)]

use stm::{Backend, ConflictReason, Error, Fault, Policy};
use stm_backends::{GlobalLock, SsStm};
use stm_delegation::{Adapter, Group, Role, Runtime, RuntimeWorker, SingleKeyDelegation};

type TestResult = Result<(), Box<dyn std::error::Error>>;

stm::stm_module! {
    pub mod accounts {
        pub transaction add(cell: Var<u32>, amount: u32) -> u32 {
            let balance = read(cell) + amount;
            write(cell, balance);
            balance
        }

        pub transaction transfer(xs: Array<2,u32>, amount: u32) -> bool {
            let from = read(xs[0]);
            check(from >= amount);
            write(xs[0], from - amount);
            write(xs[1], read(xs[1]) + amount);
            true
        }
    }
}

#[test]
fn explicit_calls_reject_foreign_stores_and_keep_budget_and_typed_results() -> TestResult {
    use accounts::*;
    let db = Stm::<SsStm>::with_layout(Layout::fixed([100, 10]))?;
    let foreign = Stm::<SsStm>::with_layout(Layout::fixed([100, 10]))?;
    for budget in [0, transfer::K - 1, transfer::K] {
        let runtime = Runtime::builder(&db)
            .yield_hook(std::thread::yield_now)
            .max_attempts(16)
            .instruction_budget(budget)
            .delegation(SingleKeyDelegation)
            .build()?;
        let mut worker = runtime.worker()?;
        let bad = transfer::bind(&foreign, foreign.values().array(), 1)?;
        assert_eq!(worker.run_report(bad), Err(Error::ForeignStore));
        let call = transfer::bind(&db, db.values().array(), 15)?;
        let (report, role) = worker.run_report(call)?;
        assert_eq!(
            (role, report.attempts, report.conflicts),
            (Role::Solo, 1, 0)
        );
        if budget < transfer::K {
            assert_eq!(report.result, Err(Error::Budget));
        } else {
            assert!(report.result?);
            let blocked = transfer::bind(&db, db.values().array(), 100)?;
            assert_eq!(worker.run(blocked), Err(Error::WouldBlock));
            let increment = add::bind(&db, db.values().at(1)?, 7)?;
            assert_eq!(worker.run(increment)?, 32);
        }
    }
    assert_eq!(db.into_values(), [85, 32]);
    assert_eq!(foreign.into_values(), [100, 10]);
    Ok(())
}

// Fail eight complete requests, then pass 24 requests to end a high
// window. Request 33 succeeds on the last attempt and 34 exhausts it.
struct Scripted;
impl Backend for Scripted {
    const ID: &'static str = "scripted";
    type Store<const N: usize> = <GlobalLock as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = (<GlobalLock as Backend>::Scratch<R, W>, u32);
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        <GlobalLock as Backend>::Tx<'a, N, R, W>;

    fn init<const N: usize>(values: [u32; N]) -> Self::Store<N> {
        GlobalLock::init(values)
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        GlobalLock::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        (GlobalLock::scratch(), 0)
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        cx.1 += 1;
        if matches!(cx.1, 1..=64 | 89..=95 | 97..=104) {
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        GlobalLock::begin(store, &mut cx.0)
    }
}

#[test]
fn same_inputs_and_attempt_limits_before_and_after_participation() -> TestResult {
    use accounts::*;
    let direct = Stm::<Scripted>::with_layout(Layout::fixed([0, 0]))?;
    let scheduled = Stm::<Scripted>::with_layout(Layout::fixed([0, 0]))?;
    let mut cx = Context::<Scripted, 1, 1>::new();
    let policy = Policy::max_attempts(8)?.with_instruction_budget(add::K);
    {
        let runtime = Runtime::builder(&scheduled)
            .yield_hook(std::thread::yield_now)
            .max_attempts(8)
            .instruction_budget(add::K)
            .build()?;
        let mut worker = runtime.worker()?;
        for n in 1..=35 {
            assert_eq!(worker.delegation_enabled(), n > 32);
            let i = (n % 2) as usize;
            let call = add::bind(&direct, direct.values().at(i)?, n)?;
            let expected = call.run(&mut cx, policy);
            let call = add::bind(&scheduled, scheduled.values().at(i)?, n)?;
            let (report, role) = worker.run_report(call)?;
            #[cfg(feature = "wait-timing")]
            assert_eq!(worker.last_call_eligible(), n > 32);
            assert_eq!(role, Role::Solo);
            assert_eq!(report, expected);
            match n {
                33 => assert_eq!((report.attempts, report.conflicts), (8, 7)),
                34 => assert_eq!((report.attempts, report.conflicts), (8, 8)),
                35 => assert_eq!((report.attempts, report.conflicts), (1, 0)),
                _ => {}
            }
        }
    }
    assert_eq!(scheduled.into_values(), direct.into_values());
    Ok(())
}

// A low-level adapter supplying only its original primary key.
struct Legacy<'s>(&'s accounts::Stm<SsStm, 2>);
impl Adapter for Legacy<'_> {
    type Request = u32;
    type Output = u32;
    type Context = accounts::Context<SsStm, 1, 1>;

    fn key(&self, _: u32) -> Option<usize> {
        Some(0)
    }

    fn run(&self, cx: &mut Self::Context, n: u32, policy: Policy) -> stm::Report<u32> {
        accounts::add::bind(self.0, self.0.values().at(0).unwrap(), n)
            .unwrap()
            .run(cx, policy)
    }
}

#[test]
fn single_key_adapters_need_no_secondary_hint_methods() -> TestResult {
    let db = accounts::Stm::<SsStm>::with_layout(accounts::Layout::fixed([10, 20]))?;
    let adapter = Legacy(&db);
    assert_eq!(adapter.alternate_keys(7), None);
    let cx = &mut accounts::Context::new();
    assert_eq!(adapter.conflict_key(cx, 7), None);
    let group = Group::new_with_yield_hook(adapter, 2, 2, 8, std::thread::yield_now)?;
    assert_eq!(group.worker()?.run(cx, 7, true).0.result, Ok(17));
    drop(group);
    assert_eq!(db.into_values(), [17, 20]);
    Ok(())
}

stm::stm_module! {
    pub mod mixed_sizes {
        pub transaction small(x: Var<u32>) -> u32 { read(x) }
        pub transaction bulk(xs: Array<98304,u32>) -> u32 {
            let mut sum = 0;
            for i in 0..32768 {
                let a = read(xs[i]);
                let b = read(xs[i + 32768]);
                let c = read(xs[i + 65536]);
                write(xs[i], b);
                write(xs[i + 32768], c);
                write(xs[i + 65536], a);
                sum = sum + a;
            }
            sum
        }
    }
}

#[test]
fn worker_size_includes_large_sibling_without_constructing_its_context() -> TestResult {
    // Only the small transaction can bind to this store. The dispatch
    // context still has to represent the entire module's static bounds.
    let db = mixed_sizes::Stm::<SsStm>::with_layout(mixed_sizes::Layout::fixed([0]))?;
    let runtime = Runtime::builder(&db)
        .max_attempts(1)
        .instruction_budget(1)
        .build()?;
    let initial = runtime.allocated_bytes();
    let bytes = runtime.worker_bytes();
    assert_eq!(
        bytes,
        size_of::<RuntimeWorker<'_, &mixed_sizes::Stm<SsStm, 1>>>()
    );
    assert!(bytes >= size_of::<mixed_sizes::Context<SsStm, 98304, 98304>>());
    assert!(bytes > 2 * 1024 * 1024);
    assert_eq!(runtime.allocated_bytes(), initial);

    let small = accounts::Stm::<SsStm>::with_layout(accounts::Layout::fixed([0, 0]))?;
    let small_runtime = Runtime::builder(&small).max_attempts(1).build()?;
    assert!(small_runtime.worker_bytes() < bytes);
    assert_eq!(
        small_runtime.worker_bytes(),
        size_of_val(&small_runtime.worker()?)
    );
    Ok(())
}
