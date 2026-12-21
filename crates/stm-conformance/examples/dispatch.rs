//! Register a queued job, with an explicit cancellation before the commit.
#![forbid(unsafe_code)]
use stm::{Fault, Policy, containers::Failure};
use stm_backends::Tl2;
use stm_workloads::dispatch as jobs;

fn main() {
    let db = jobs::Stm::<Tl2>::new().unwrap();
    let mut cx = jobs::Context::<Tl2>::new();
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
    let state = db.into_values();
    assert_eq!(state.count, 1);
    assert!(state.incoming().next().is_none());
    assert!(state.active().eq([(42, 99)]));
}

#[test]
fn register_and_cancel() {
    main();
}

#[test]
fn dictionary_checks_symbol_ownership_and_rolls_back_a_full_queue() {
    use stm::containers::{FixedStr, Symbols};
    use stm_workloads::dictionary as text;

    let symbols = Symbols::new(["red", "blue"]).unwrap();
    let other = Symbols::new(["red", "blue"]).unwrap();
    let db = text::Stm::<Tl2>::new(&symbols).unwrap();
    let mut cx = text::Context::<Tl2>::new();
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let id = symbols.id("blue").unwrap();
    let sent = text::Status::Sent { seq: u64::MAX };
    assert!(text::mark::bind(&db, other.id("blue").unwrap(), sent).is_err());
    assert_eq!(
        text::mark::bind(&db, id, sent)
            .unwrap()
            .run(&mut cx, policy)
            .result,
        Ok(true)
    );

    let item = |id| text::Entry {
        id,
        amount: i32::MIN,
        flag: true,
    };
    let keys = ["a", "b", "c"].map(|name| FixedStr::new(name).unwrap());
    for (i, key) in keys.into_iter().enumerate() {
        assert_eq!(
            text::save::bind(&db, key, item(i as u64))
                .unwrap()
                .run(&mut cx, policy)
                .result,
            Ok(true)
        );
        assert_eq!(
            text::copy::bind(&db, key)
                .unwrap()
                .run(&mut cx, policy)
                .result,
            if i == 2 {
                Err(Failure::Full)
            } else {
                Ok(i as u64)
            }
        );
    }
    assert_eq!(
        text::find::bind(&db, keys[2])
            .unwrap()
            .run(&mut cx, policy)
            .result,
        Ok(item(2))
    );
    assert_eq!(
        text::take::bind(&db).unwrap().run(&mut cx, policy).result,
        Ok(item(0))
    );
    let state = db.into_values();
    assert!(state.items().eq([(keys[2], item(2))]));
    assert!(state.queue().eq([item(1)]));
    assert!(state.codes().eq([(id, sent)]));
}
