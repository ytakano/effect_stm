#![forbid(unsafe_code)]
#![cfg(any(
    feature = "global",
    feature = "ss-stm",
    feature = "tl2",
    feature = "norec",
    feature = "dctl",
    feature = "dcotl",
    feature = "2plsf",
    feature = "multiverse"
))]

use effect_stm::prelude::*;

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 0 }
        pub transaction add(x: u32, cancel: bool) -> u32 {
            write(count, read(count) + 1);
            if cancel { abort(7); }
            write(count, read(count) + x);
            read(count)
        }
    }
}

fn rollback<B: Backend>() {
    let db = counter::Stm::<B>::new().unwrap();
    let mut cx = counter::Context::<B>::new();
    let policy = Policy::max_attempts(3).unwrap();
    for (x, cancel, fault) in [
        (1, true, Fault::Aborted(7)),
        (u32::MAX, false, Fault::Arithmetic),
    ] {
        let report = counter::add::bind(&db, x, cancel)
            .unwrap()
            .run(&mut cx, policy);
        assert_eq!(
            (report.result, report.attempts),
            (Err(Failure::Stm(fault)), 1)
        );
    }
    let report = counter::add::bind(&db, 41, false)
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!(report.result, Ok(42));
    assert_eq!(db.into_values().count, 42);
}

macro_rules! selected_backends {
    ($check:ident) => {{
        #[cfg(feature = "global")]
        $check::<GlobalLock>();
        macro_rules! versioned {
            ($feature:literal, $normal:ident, $narrow:ident, $id:literal) => {
                #[cfg(all(feature = $feature, any(feature = "version64", not(feature = "version32"))))]
                {
                    assert_eq!($normal::ID, concat!($id, "-64"));
                    $check::<$normal>();
                }
                #[cfg(all(feature = $feature, feature = "version32"))]
                {
                    assert_eq!($narrow::ID, $id);
                    $check::<$narrow>();
                }
            };
        }
        versioned!("ss-stm", SsStm, SsStm32, "ss-stm");
        versioned!("tl2", Tl2, Tl232, "tl2-bounded");
        versioned!("norec", Norec, Norec32, "norec-bounded");
        versioned!("dctl", Dctl, Dctl32, "dctl-bounded");
        versioned!("dcotl", Dcotl, Dcotl32, "dcotl-bounded");
        versioned!("2plsf", TwoPlsf, TwoPlsf32, "2plsf-bounded");
        versioned!("multiverse", Multiverse, Multiverse32, "multiverse-bounded");
    }};
}

#[test]
fn selected_backends_reuse_the_same_context_after_failure() {
    selected_backends!(rollback);
}

fn worker<B: Backend>() {
    let db = counter::Stm::<B>::new().unwrap();
    let mut worker = db.worker();
    assert_eq!(worker.add(1, true), Err(Failure::Stm(Fault::Aborted(7))));
    assert_eq!(
        worker.add(u32::MAX, false),
        Err(Failure::Stm(Fault::Arithmetic))
    );
    assert_eq!(worker.add(41, false), Ok(42));
    let policy = Policy::max_attempts(1).unwrap().with_instruction_budget(0);
    assert_eq!(
        db.worker_with(policy).add(0, false),
        Err(Failure::Stm(Fault::Budget))
    );
    assert_eq!(worker.add(0, false), Ok(43));
    assert_eq!(db.into_values().count, 43);
}

#[test]
fn selected_backends_support_direct_worker_calls() {
    selected_backends!(worker);
}

#[cfg(feature = "alloc")]
#[test]
fn grow_with_selected_backends() {
    selected_backends!(grow);
}

#[cfg(feature = "alloc")]
fn grow<B: effect_stm::spi::SegmentedBackend>() {
    use effect_stm::alloc::{GrowthPolicy, GrowthStatus, Host, Manager, run_with_growth};

    stm_module! {
        pub mod journal {
            pub shared {
                count: u32 = 0,
                #[growable]
                events: List<u32, 65>,
            }
            pub transaction append(id: u32) -> u32 {
                write(count, read(count) + 1);
                events.push_back(id);
                read(count)
            }
        }
    }

    let builder = journal::Stm::<B>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let db = builder.budget(budget).new().unwrap();
    let mut cx = journal::Context::<B>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let mut manager = Manager::<B>::new(policy).unwrap();
    let call = journal::append::bind(&db, 42).unwrap();
    let limit = GrowthPolicy {
        max_additions: 1,
        max_resubmissions: 1,
    };
    let run = run_with_growth(
        call,
        &mut cx,
        policy.with_instruction_budget(journal::append::K),
        &mut manager,
        limit,
    );
    assert!(matches!(run.status, GrowthStatus::Complete));
    assert_eq!((run.additions, run.resubmissions), (1, 1));
    assert_eq!(run.user.result, Ok(1));
    let state = db.into_values().unwrap();
    assert_eq!(state.count, 1);
    assert!(state.events().eq([42]));
}
