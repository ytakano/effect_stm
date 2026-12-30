//! Exercise attempt-local storage without giving it any shared log space.
#![forbid(unsafe_code)]

use stm::{Fault, Policy, containers::Failure};
use stm_backends::SsStm;
use stm_reference::containers::{Failure as LogicalFailure, Model, Observer, Value};

macro_rules! fixture {
    ($($source:tt)*) => {
        stm::stm_module! { $($source)* }
        const SOURCE: &str = stringify!($($source)*);
    };
}

fixture! {
    pub mod attempt {
        pub shared { last: u32 = 0 }
        fn identity(q: u32) -> u32 { q }
        pub transaction local_only(i: u32) -> u32 {
            local { q: Queue<u32, 2>, seen: BitSet<33>, second: Queue<u32, 1>, flags: BitSet<1> }
            check(q.is_empty());
            check(!seen.contains(i));
            check(seen.insert(i));
            check(!seen.insert(i));
            check(seen.contains(i));
            check(flags.insert(0));
            check(seen.remove(i));
            check(!seen.remove(i));
            check(flags.contains(0));
            q.push_back(i);
            q.push_back(1);
            check(q.len() == 2);
            second.push_back(identity(q.pop_front()));
            q.push_back(2);
            check(q.pop_front() == 1);
            check(q.pop_front() == 2);
            check(q.is_empty());
            second.pop_front()
        }
        pub transaction stage(i: u32, mode: u32) -> u32 {
            local { seen: BitSet<33>, q: Queue<u32, 1>, second: Queue<u32, 1> }
            check(seen.insert(32));
            check(q.is_empty());
            check(second.is_empty());
            q.push_back(i);
            write(last, i);
            if mode == 1 { abort(7); }
            if mode == 2 { q.push_back(9); }
            if mode == 3 { seen.contains(i); }
            if mode == 4 { return 1; }
            if mode == 5 { second.push_back(8); }
            if mode == 6 { q.clear(); }
            if mode == 7 { retry(); }
            q.pop_front()
        }
        pub transaction inspect() -> u32 { read(last) }
        pub transaction choice() -> u32 { or_else({ retry(); }, { read(last) }) }
        pub transaction drain(n: u32) -> u32 {
            local { q: Queue<u32, 2> }
            q.push_back(4);
            q.push_back(5);
            let mut sum = 0;
            for j in 0..bounded(n, 3) {
                if q.is_empty() { break; }
                sum = sum + q.pop_front();
            }
            sum
        }
        pub transaction collect(i: u32, mode: u32) -> u32 {
            local { stack: Stack<u32, 2>, ids: Vec<u32, 2>, table: [u32; 3] }
            check(stack.is_empty());
            check(ids.is_empty());
            check(table.get(2) == 0);
            check(table.len() == 3);
            stack.push(i);
            stack.push(2);
            check(stack.len() == 2);
            table.set(stack.pop(), i);
            ids.push(table.get(2));
            if mode == 1 { return i; }
            if mode == 2 { ids.set(1, i); }
            if mode == 3 { table.set(3, i); }
            if mode == 4 { ids.clear(); return ids.get(0); }
            if mode == 5 { stack.push(1); stack.push(2); }
            if mode == 6 { stack.clear(); return stack.pop(); }
            if mode == 7 { ids.push(1); ids.push(2); }
            ids.push(stack.pop() + 1);
            ids.set(0, ids.pop());
            check(ids.len() == 1);
            ids.get(0)
        }
    }
}

fn policy(budget: u32) -> Policy {
    Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(budget)
}

struct Ticks(u32);
impl Observer for Ticks {
    fn tick(&mut self) -> Result<(), LogicalFailure> {
        self.0 += 1;
        Ok(())
    }
}

#[test]
fn local_only_has_exact_budget_and_no_shared_access() {
    use attempt::{Context, Stm, local_only as op};
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let tx = &module.transactions[0];
    let mut model = Model::new(&module.store)
        .with_initial(vec![vec![Value::U32(0)]])
        .unwrap();
    assert_eq!((op::READ_BOUND, op::WRITE_BOUND), (0, 0));
    assert_eq!(op::PROGRAM_HASH, tx.program_hash(&module.store));
    assert_eq!(op::LOCAL_WORDS, 4 + 2 + 3 + 1);
    assert_eq!(attempt::LOCAL_WORDS, op::LOCAL_WORDS);
    assert_eq!(attempt::inspect::LOCAL_WORDS, 0);
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = Context::<SsStm, 0, 0>::new();
    for i in [0, 31, 32] {
        let call = op::bind(&db, i).unwrap();
        let mut ticks = Ticks(0);
        assert_eq!(
            model.run_observed(&tx.args, &tx.code, &[Value::U32(i)], &mut ticks),
            Ok(Value::U32(i))
        );
        assert_eq!(ticks.0, op::K);
        for budget in 0..op::K {
            let report = call.run(&mut cx, policy(budget));
            assert_eq!(
                report.result,
                Err(Failure::Stm(Fault::Budget)),
                "{i} at {budget}"
            );
        }
        assert_eq!(call.run_metered(&mut cx, policy(op::K)).result, Ok(i));
        assert_eq!(call.run(&mut cx, policy(op::K)).result, Ok(i));
    }
    for i in [33, u32::MAX] {
        assert_eq!(
            op::bind(&db, i).unwrap().run(&mut cx, policy(op::K)).result,
            Err(Failure::Stm(Fault::OutOfBounds))
        );
    }
}

#[test]
fn failures_discard_staged_writes_and_never_leak_frontiers() {
    use Value::U32;
    use attempt::*;
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let tx = &module.transactions[1];
    let inspect_tx = &module.transactions[2];
    let mut model = Model::new(&module.store)
        .with_initial(vec![vec![U32(0)]])
        .unwrap();
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = Context::<SsStm>::new();
    let policy = policy(u32::MAX);
    let mut before = 0;
    for (mode, fault, logical) in [
        (
            1,
            Failure::Stm(Fault::Aborted(7)),
            LogicalFailure::Stm(Fault::Aborted(7)),
        ),
        (2, Failure::Full, LogicalFailure::Full),
        (
            3,
            Failure::Stm(Fault::OutOfBounds),
            LogicalFailure::Stm(Fault::OutOfBounds),
        ),
        (4, Failure::Limit, LogicalFailure::Limit),
        (5, Failure::Limit, LogicalFailure::Limit),
        (6, Failure::Empty, LogicalFailure::Empty),
        (
            7,
            Failure::Stm(Fault::WouldBlock),
            LogicalFailure::Stm(Fault::WouldBlock),
        ),
    ] {
        let failure = stage::bind(&db, 99, mode).unwrap();
        assert_eq!(failure.run(&mut cx, policy).result, Err(fault));
        assert_eq!(failure.run_metered(&mut cx, policy).result, Err(fault));
        assert_eq!(
            model.run(&tx.args, &tx.code, &[U32(99), U32(mode)]),
            Err(logical)
        );
        assert_eq!(
            inspect::bind(&db).unwrap().run(&mut cx, policy).result,
            Ok(before)
        );
        assert_eq!(
            model.run(&inspect_tx.args, &inspect_tx.code, &[]),
            Ok(U32(before))
        );
        assert_eq!(
            model.run(&tx.args, &tx.code, &[U32(mode), U32(0)]),
            Ok(U32(mode))
        );
        assert_eq!(
            stage::bind(&db, mode, 0)
                .unwrap()
                .run(&mut cx, policy)
                .result,
            Ok(mode)
        );
        assert_eq!(
            choice::bind(&db).unwrap().run(&mut cx, policy).result,
            Ok(mode)
        );
        before = mode;
    }
    for (n, expected) in [(1, Err(Failure::Limit)), (2, Ok(9)), (3, Ok(9))] {
        assert_eq!(
            drain::bind(&db, n).unwrap().run(&mut cx, policy).result,
            expected
        );
    }
    assert_eq!(db.into_values().last, before);
}

#[test]
fn stack_requires_completion_while_vector_results_and_array_writes_are_private() {
    use Value::U32;
    use attempt::{Context, Stm, collect as op};
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let tx = module
        .transactions
        .iter()
        .find(|t| t.name == "collect")
        .unwrap();
    let mut model = Model::new(&module.store)
        .with_initial(vec![vec![U32(0)]])
        .unwrap();
    assert_eq!(
        (op::READ_BOUND, op::WRITE_BOUND, op::LOCAL_WORDS),
        (0, 0, 9)
    );
    assert_eq!(op::PROGRAM_HASH, tx.program_hash(&module.store));
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx = Context::<SsStm, 0, 0>::new();
    let policy = policy(op::K);
    for (mode, fault, logical) in [
        (1, Failure::Limit, LogicalFailure::Limit),
        (
            2,
            Failure::Stm(Fault::OutOfBounds),
            LogicalFailure::Stm(Fault::OutOfBounds),
        ),
        (
            3,
            Failure::Stm(Fault::OutOfBounds),
            LogicalFailure::Stm(Fault::OutOfBounds),
        ),
        (
            4,
            Failure::Stm(Fault::OutOfBounds),
            LogicalFailure::Stm(Fault::OutOfBounds),
        ),
        (5, Failure::Full, LogicalFailure::Full),
        (6, Failure::Empty, LogicalFailure::Empty),
        (7, Failure::Full, LogicalFailure::Full),
    ] {
        let failed = op::bind(&db, 99, mode).unwrap();
        assert_eq!(failed.run(&mut cx, policy).result, Err(fault));
        assert_eq!(failed.run_metered(&mut cx, policy).result, Err(fault));
        assert_eq!(
            model.run(&tx.args, &tx.code, &[U32(99), U32(mode)]),
            Err(logical)
        );
        let ok = op::bind(&db, mode, 0).unwrap();
        assert_eq!(ok.run(&mut cx, policy).result, Ok(mode + 1));
        assert_eq!(ok.run_metered(&mut cx, policy).result, Ok(mode + 1));
        assert_eq!(
            model.run(&tx.args, &tx.code, &[U32(mode), U32(0)]),
            Ok(U32(mode + 1))
        );
    }
}

effect_stm::stm_module! {
    pub mod private_views {
        pub shared { value: u32 = 9 }
        pub transaction stop() -> u32 {
            local { q: Queue<u32, 1> }
            q.push_back(read(value));
            abort(1);
        }
        pub transaction pass(LOCAL_WORDS: u32) -> u32 { LOCAL_WORDS }
    }
}

#[test]
fn generated_context_keeps_backend_access_and_dsl_parameter_names_work() {
    use private_views::{Context, Stm, stop};
    let db = Stm::<SsStm>::new().unwrap();
    let mut cx: Context<SsStm> = Default::default();
    assert_eq!(
        stop::bind(&db)
            .unwrap()
            .run(&mut cx, policy(stop::K))
            .result,
        Err(Failure::Stm(Fault::Aborted(1)))
    );
    let _: &mut <SsStm as stm::Backend>::Scratch<1, 0> = cx.scratch();
    let _: Option<stm::Counters> = cx.take_counters();
    let _: Option<usize> = cx.last_conflict_slot();
    assert_eq!(db.worker().pass(37), Ok(37));
}
