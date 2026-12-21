//! Register a queued job, with an explicit cancellation before the commit.
#![forbid(unsafe_code)]
use stm::{Fault, Policy, containers::Failure};
use stm_backends::Tl2;
use stm_workloads::dispatch as jobs;

fn main() {
    let db = jobs::Stm::<Tl2>::new();
    let mut cx = jobs::Context::<Tl2, 192, 192>::new();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(jobs::register::K);

    let queued = jobs::enqueue::bind(&db, 42).unwrap().run(&mut cx, policy);
    assert_eq!(queued.result, Ok(1));

    let cancelled = jobs::register::bind(&db, 99, true)
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!(cancelled.result, Err(Failure::Stm(Fault::Aborted(7))));
    assert_eq!(
        jobs::first::bind(&db).unwrap().run(&mut cx, policy).result,
        Ok(42)
    );

    let registered = jobs::register::bind(&db, 99, false)
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!(registered.result, Ok(42));
    assert_eq!(
        jobs::lookup::bind(&db, 42)
            .unwrap()
            .run(&mut cx, policy)
            .result,
        Ok(99)
    );
    assert_eq!(
        jobs::completed::bind(&db)
            .unwrap()
            .run(&mut cx, policy)
            .result,
        Ok(1)
    );
}
