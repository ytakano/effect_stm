//! Dispatch must preserve the original binding, budget and commit notification.
#![forbid(unsafe_code)]

use stm::{
    Error, Policy, Report, WaitPolicy, WaitPoll,
    dispatch::{BoundCall, Store},
};
use stm_backends::Tl2;
use stm_host::HostWaitPort;

fn execute<S: Store<Failure = Error>, C: BoundCall<S>>(
    store: S,
    cx: &mut S::Context,
    call: C,
    policy: Policy,
) -> Report<C::Output> {
    let input = call.prepare(&store).unwrap();
    store.run(cx, input.request, policy).map(C::decode)
}

stm::stm_module! {
    pub mod explicit {
        pub struct Pair { first: u64, second: i32 }
        pub layout Records { values: Fixed<5,Pair> }
        pub transaction update(a: Var<Pair>, b: Var<Pair>, c: Var<Pair>, d: Var<Pair>, n: Pair) -> Pair {
            write(a,n);
            write(b,n);
            write(c,n);
            write(d,n);
            read(a)
        }
        pub transaction load(xs: Array<5,Pair>, i: u32) -> Pair { read(xs[i]) }
        pub transaction fill(xs: Array<257,u32>) -> u32 {
            let mut sum = 0;
            for i in 0..257 {
                write(xs[i],read(xs[i]) + 1);
                sum = sum + read(xs[i]);
            }
            sum
        }
        pub transaction observe(x: Var<u32>) -> bool {
            check(read(x) != 0);
            true
        }
        pub transaction put(x: Var<u32>, n: u32) -> u32 {
            write(x,n);
            n
        }
    }
}

#[test]
fn aliases_use_physical_word_offsets_and_foreign_packets_cannot_run() {
    use explicit::*;
    let old = Pair {
        first: 0,
        second: 0,
    };
    let new = Pair {
        first: u64::MAX,
        second: i32::MIN,
    };
    let make = || Stm::<Tl2>::with_layout(Records { values: [old; 5] }).unwrap();
    let db = make();
    let other = make();
    let at = |i| db.values().at(i).unwrap();
    let call = || update::bind(&db, at(3), at(0), at(4), at(0), new).unwrap();
    let policy = Policy::max_attempts(3).unwrap();
    let mut cx = (&db).context();
    let prepared = call().prepare(&&db).unwrap();
    assert_eq!(prepared.keys, [9, 12, 0]);
    assert_eq!(prepared.write_bound, update::WRITE_BOUND);
    assert_eq!(call().prepare(&&other).err(), Some(Error::ForeignStore));
    let rejected = (&other).run(&mut cx, prepared.request, policy);
    assert_eq!((rejected.attempts, rejected.conflicts), (0, 0));
    assert_eq!(rejected.result.err(), Some(Error::ForeignStore));
    assert_eq!(execute(&db, &mut cx, call(), policy).result, Ok(new));
    let load = load::bind(&db, db.values().array(), u32::MAX).unwrap();
    let read = load.prepare(&&db).unwrap();
    assert_eq!((read.write_bound, read.keys), (0, [usize::MAX; 3]));
    let fault = (&db).run(&mut cx, read.request, policy);
    assert_eq!(fault.result.err(), Some(Error::OutOfBounds));
    assert_eq!(fault.attempts, 1);
    assert_eq!(db.into_values(), [new, old, old, new, new]);
    assert_eq!(other.into_values(), [old; 5]);
}

#[test]
fn budget_above_default_can_reach_all_distinct_array_words() {
    use explicit::*;
    let db = Stm::<Tl2>::with_layout(Layout::fixed([0; 258])).unwrap();
    let mut cx = (&db).context();
    let call = || fill::bind(&db, db.values().slice::<257>(1).unwrap()).unwrap();
    let policy = Policy::max_attempts(2).unwrap();
    assert_eq!(
        call().prepare(&&db).unwrap().keys,
        [1, usize::MAX, usize::MAX]
    );
    for budget in [0, fill::K - 1, fill::K] {
        let report = execute(&db, &mut cx, call(), policy.with_instruction_budget(budget));
        assert_eq!(
            report.result,
            if budget == fill::K {
                Ok(257)
            } else {
                Err(Error::Budget)
            }
        );
        assert_eq!((report.attempts, report.conflicts), (1, 0));
    }
    let words = db.into_values();
    assert_eq!(words[0], 0);
    assert_eq!(words[1..], [1; 257]);
}

#[test]
fn synchronous_dispatch_honors_waiter_admission_and_notifies_only_on_commit() {
    use explicit::*;
    let db = Stm::<Tl2>::with_layout(Layout::fixed([0]))
        .unwrap()
        .with_waiters::<1, _>(HostWaitPort::new());
    let policy = Policy::max_attempts(2).unwrap();
    let mut cx = (&db).context();
    let mut reader = Context::<Tl2, 1, 0>::new();
    let cell = || db.values().at(0).unwrap();
    let call = || put::bind_wait(&db, cell(), 42).unwrap();
    let wait = observe::bind_wait(&db, cell()).unwrap().poll(
        &mut reader,
        policy,
        WaitPolicy::max_resubmissions(2),
    );
    let WaitPoll::Pending(pending) = wait else {
        panic!("expected a waiter")
    };
    let failed = execute(
        &db,
        &mut cx,
        call(),
        policy.with_instruction_budget(put::K - 1),
    );
    assert_eq!(failed.result, Err(Error::Budget));
    assert!(pending.registration().is_armed().unwrap());
    assert_eq!(execute(&db, &mut cx, call(), policy).result, Ok(42));
    assert!(!pending.registration().is_armed().unwrap());
    let WaitPoll::Ready(report) = pending.resume() else {
        panic!("missing commit notification")
    };
    assert_eq!(report.last.unwrap().result, Ok(true));
    db.close_waiters();
    let closed = execute(&db, &mut cx, call(), policy);
    assert_eq!(closed.result, Err(Error::WouldBlock));
    assert_eq!((closed.attempts, closed.conflicts), (0, 0));
}
