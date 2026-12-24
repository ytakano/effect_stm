//! Exercise the port's growable journal using the host's allocator.
#![forbid(unsafe_code)]

use effect_stm::{
    Policy,
    alloc::{GrowthPolicy, GrowthStatus, Host, Manager, run_with_growth},
    containers::Failure,
};
use stm_awkernel::journal;

fn main() {
    #[cfg(all(
        feature = "ss-stm",
        any(feature = "version64", not(feature = "version32"))
    ))]
    exercise::<stm_awkernel::SsStm>();
    #[cfg(all(feature = "ss-stm", feature = "version32"))]
    exercise::<stm_awkernel::SsStm32>();
    #[cfg(all(
        feature = "tl2-bounded",
        any(feature = "version64", not(feature = "version32"))
    ))]
    exercise::<stm_awkernel::Tl2>();
    #[cfg(all(feature = "tl2-bounded", feature = "version32"))]
    exercise::<stm_awkernel::Tl232>();
    #[cfg(feature = "global-try")]
    exercise::<stm_awkernel::GlobalLock>();
    #[cfg(all(
        feature = "norec-bounded",
        any(feature = "version64", not(feature = "version32"))
    ))]
    exercise::<stm_awkernel::Norec>();
    #[cfg(all(feature = "norec-bounded", feature = "version32"))]
    exercise::<stm_awkernel::Norec32>();
}

fn exercise<B: effect_stm::spi::SegmentedBackend>() {
    let builder = journal::Stm::<B>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let db = builder.budget(budget).new().unwrap();
    let mut cx = journal::Context::<B>::new();
    let policy = Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(journal::append::K);
    let call = journal::append::bind(&db, 42).unwrap();

    // The failed attempt must roll back the count before resubmission.
    assert_eq!(
        call.run(&mut cx, policy).result,
        Err(Failure::PoolExhausted)
    );
    assert_eq!(db.management().storage_info().unwrap().published, 0);

    let mut manager = Manager::<B>::new(Policy::max_attempts(3).unwrap()).unwrap();
    let limit = GrowthPolicy {
        max_additions: 1,
        max_resubmissions: 1,
    };
    let run = run_with_growth(call, &mut cx, policy, &mut manager, limit);
    assert!(matches!(run.status, GrowthStatus::Complete));
    assert_eq!((run.additions, run.resubmissions), (1, 1));
    assert_eq!(run.user.result, Ok(1));
    let state = db.into_values().unwrap();
    assert_eq!(state.count, 1);
    assert!(state.events().eq([42]));
}

#[test]
fn growth_retries_the_rolled_back_append_once() {
    main();
}
