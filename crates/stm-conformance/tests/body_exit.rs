//! Compare internal body exits before the legacy API maps both a condition
//! wait and an exhausted fixed pool to WouldBlock.
#![forbid(unsafe_code)]

use std::num::NonZeroU32;
use stm::{Attempt, Backend, Error, Fault, Policy, containers};
use stm_backends::GlobalLock;
use stm_reference::{Input, Store};
use stm_spi::BodyExit::{self, Failure, Retry};

macro_rules! fixture {
    ($source:ident, $($dsl:tt)*) => {
        const $source: &str = stringify!($($dsl)*);
        stm_fixtures::body_fixture! { $($dsl)* }
    };
}

fixture!(FIXED,
    pub mod fixed {
        pub layout One { nodes: Pool<1, u32, FreeList> }
        fn gate(mode:u32) -> u32 {
            if mode==0 { retry(); }
            check(mode!=1);
            7
        }
        pub transaction take(p: Pool<1, u32>, mode:u32) -> u32 {
            let x = gate(mode);
            let a = alloc(p);
            x
        }
    }
);

// All reads return zero, including the free-list head. No case reaches a
// write or commit. Capture the reason at the abort boundary.
#[derive(Default)]
struct FullPool(Option<BodyExit<Fault>>);

impl Store for FullPool {
    fn begin(&mut self) -> Result<(), Fault> {
        Ok(())
    }
    fn read(&mut self, _: usize) -> Result<u32, Fault> {
        Ok(0)
    }
    fn write(&mut self, _: usize, _: u32) -> Result<(), Fault> {
        unreachable!()
    }
    fn abort(&mut self, _: Fault) {
        unreachable!()
    }
    fn abort_body(&mut self, exit: BodyExit<Fault>) {
        assert_eq!(self.0.replace(exit), None);
    }
    fn commit(&mut self) -> Result<(), Fault> {
        unreachable!()
    }
}

#[test]
fn explicit_retry_check_and_pool_shortage_have_distinct_exits() {
    let module = stm_compiler::compile(FIXED.parse().unwrap()).unwrap();
    let program = &module.transactions[0].program;
    assert_eq!(program.program_hash(), fixed::take::PROGRAM_HASH);
    let db = fixed::Stm::<GlobalLock>::with_layout(fixed::One::empty()).unwrap();
    let mut cx = fixed::Context::<GlobalLock, 8, 8>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let bind = |mode| fixed::take::bind(&db, db.nodes(), mode).unwrap();
    assert_eq!(bind(2).run(&mut cx, policy).result, Ok(7));
    let raw = GlobalLock::init([0; 5]);
    let mut scratch = GlobalLock::scratch::<8, 8>();
    for (mode, expected) in [(0, Retry), (1, Retry), (2, Failure(Fault::WouldBlock))] {
        let inputs = [Input::Pool { base: 0, worker: 0 }, Input::Scalar(mode)];
        let mut store = FullPool::default();
        let outcome = stm_reference::run(
            program,
            &inputs,
            &mut store,
            NonZeroU32::MIN,
            fixed::take::K,
        );
        assert_eq!(store.0, Some(expected));
        assert_eq!(outcome.result, Err(Fault::WouldBlock));
        for metered in [true, false] {
            let mut tx = GlobalLock::begin(&raw, &mut scratch).unwrap();
            let call = bind(mode);
            let result = if metered {
                call.body::<true>(&mut tx, &mut policy.start())
            } else {
                call.body::<false>(&mut tx, &mut policy.start())
            };
            tx.abort();
            assert_eq!(result, Err(expected));
        }
        let report = bind(mode).run(&mut cx, policy);
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (Err(Error::WouldBlock), 1, 0)
        );
    }
}

fixture!(CONTAINER,
    pub mod queues {
        pub store { q: RingQueue<u32, 1> }
        pub transaction take(mode:u32) -> u32 {
            if mode==0 { retry(); }
            check(mode!=1);
            if mode==2 { abort(7); }
            q.pop_front()
        }
    }
);

#[test]
fn guards_keep_their_reason_and_an_empty_pop_is_an_error() {
    use containers::{Failure as F, Layout, Tx};
    use stm_reference::containers::{Failure as Ref, Model, Value};
    let module = stm_compiler::containers::compile(CONTAINER.parse().unwrap()).unwrap();
    let def = &module.transactions[0];
    assert_eq!(def.program_hash(&module.store), queues::take::PROGRAM_HASH);
    let (p, n, d) = module.store.layout();
    let layout = Layout::new(p as usize, n as usize, d as usize);
    let db = queues::Stm::<GlobalLock>::new();
    let mut model = Model::new(&module.store);
    let raw = GlobalLock::init([0; 3]);
    let mut scratch = GlobalLock::scratch::<8, 8>();
    for (mode, expected, reference) in [
        (0, Retry, Retry),
        (1, Retry, Retry),
        (
            2,
            Failure(F::Stm(Fault::Aborted(7))),
            Failure(Ref::Stm(Fault::Aborted(7))),
        ),
        (3, Failure(F::Empty), Failure(Ref::Empty)),
    ] {
        let result = model.run_body(&def.args, &def.code, &[Value::U32(mode)], &mut ());
        assert_eq!(result, Err(reference));
        let call = queues::take::bind(&db, mode).unwrap();
        let budget = queues::take::K;
        for metered in [true, false] {
            let mut tx = GlobalLock::begin(&raw, &mut scratch).unwrap();
            let result = if metered {
                call.body(&mut Tx::<_, true>::new(&mut tx, layout, budget))
            } else {
                call.body(&mut Tx::<_, false>::new(&mut tx, layout, budget))
            };
            tx.abort();
            assert_eq!(result, Err(expected));
        }
        let mut cx = queues::Context::<GlobalLock, 8, 8>::new();
        let policy = Policy::max_attempts(3)
            .unwrap()
            .with_instruction_budget(budget);
        let report = call.run(&mut cx, policy);
        assert_eq!(report, call.run_metered(&mut cx, policy));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        assert_eq!(
            report.result,
            Err(expected.into_error(F::Stm(Fault::WouldBlock)))
        );
    }
}

fixture!(SHARED,
    pub mod shared {
        pub shared { value: u32 = 0 }
        fn wait() -> u32 {
            if read(value)==0 { retry(); }
            42
        }
        pub transaction take() -> u32 {
            wait()
        }
    }
);

#[test]
fn shared_helper_propagates_retry_but_budget_can_stop_it_first() {
    use containers::{Failure as F, Layout, Tx};
    use stm_reference::containers::Model;
    let module = stm_compiler::containers::compile(SHARED.parse().unwrap()).unwrap();
    let def = &module.transactions[0];
    assert_eq!(def.program_hash(&module.store), shared::take::PROGRAM_HASH);
    let mut model = Model::new(&module.store)
        .with_initial(vec![vec![stm_reference::containers::Value::U32(0)]])
        .unwrap();
    assert_eq!(
        model.run_body(&def.args, &def.code, &[], &mut ()),
        Err(Retry)
    );
    let db = shared::Stm::<GlobalLock>::new().unwrap();
    let raw = GlobalLock::init([0]);
    let mut scratch = GlobalLock::scratch::<1, 0>();
    let mut cx = shared::Context::<GlobalLock>::new();
    let call = shared::take::bind(&db).unwrap();
    let layout = Layout::new(1, 0, 1);
    let mut saw_retry = false;
    for budget in 0..=shared::take::K {
        let mut tx = GlobalLock::begin(&raw, &mut scratch).unwrap();
        let result = call.body(&mut Tx::<_, true>::new(&mut tx, layout, budget));
        tx.abort();
        if budget == shared::take::K {
            assert_eq!(result, Err(Retry));
            let mut tx = GlobalLock::begin(&raw, &mut scratch).unwrap();
            let unmetered = call.body(&mut Tx::<_, false>::new(&mut tx, layout, budget));
            tx.abort();
            assert_eq!(unmetered, Err(Retry));
        }
        if result == Err(Retry) {
            assert_ne!(budget, 0);
            saw_retry = true;
        } else {
            assert!(!saw_retry);
            assert_eq!(result, Err(Failure(F::Stm(Fault::Budget))));
        }
        let policy = Policy::max_attempts(3)
            .unwrap()
            .with_instruction_budget(budget);
        let expected = if saw_retry {
            Fault::WouldBlock
        } else {
            Fault::Budget
        };
        assert_eq!(call.run(&mut cx, policy).result, Err(F::Stm(expected)));
    }
    assert!(saw_retry);
}
