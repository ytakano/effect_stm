//! Interleave real block-backed attempts at the second value sample,
//! on explicit abort and in the middle of multi-cell publication.
use super::{
    ConflictReason, Event, Observed, Policy, Recorder, Step,
    shared::inbox::{Context, Stm, inspect, publish},
    ss_hints::race,
};
use stm::{Fault, containers::Failure};
use stm_backends::{Growing, IndividualVersions, model::FixedFixture};
use stm_host::logs::Blocks;
use stm_spi::{GrowingBackend, LogSide, VersionGroups};

struct Siblings;
impl VersionGroups for Siblings {
    const FIXED: &'static [(usize, usize)] = &[(1, 0), (2, 0)];
}

type Instrumented<M> = <Growing<Blocks, M> as FixedFixture>::Instrumented<Recorder>;

fn expanded<B: GrowingBackend>() -> Context<Observed<B>, 1, 1> {
    let mut cx = Context::<Observed<B>, 1, 1>::new();
    for side in [LogSide::Read, LogSide::Write] {
        B::grow_log(cx.scratch(), side, 6, 1, usize::MAX).unwrap();
    }
    cx
}

fn checks<B: GrowingBackend>() {
    let once = Policy::max_attempts(1).unwrap();
    let initial = [0; 6];
    let committed = [3, 2, 1, 1, 0, 99];
    for stop in [Event::Atomic(Step::Candidate(1, 0)), Event::Abort] {
        let db = Stm::<Observed<B>>::new().unwrap();
        let mut reader = expanded::<B>();
        let mut writer = expanded::<B>();
        let (report, history) = race(
            stop,
            1,
            || {
                inspect::bind(&db, true)
                    .unwrap()
                    .run_metered(&mut reader, once)
            },
            || {
                assert_eq!(
                    publish::bind(&db, false)
                        .unwrap()
                        .run(&mut writer, once)
                        .result,
                    Ok(1)
                )
            },
        );
        let expected = if stop == Event::Abort {
            Err(Failure::Stm(Fault::Aborted(7)))
        } else {
            Err(Failure::RetryLimit {
                last: ConflictReason::Read,
            })
        };
        assert_eq!(report.result, expected);
        history.check(initial, committed, committed);
        assert_eq!(
            inspect::bind(&db, false)
                .unwrap()
                .run(&mut reader, once)
                .result,
            Ok(1)
        );
    }

    let db = Stm::<Observed<B>>::new().unwrap();
    let mut reader = expanded::<B>();
    let mut writer = expanded::<B>();
    let (report, history) = race(
        Event::Atomic(Step::Store(3)),
        1,
        || publish::bind(&db, false).unwrap().run(&mut writer, once),
        || {
            assert_eq!(
                inspect::bind(&db, false)
                    .unwrap()
                    .run(&mut reader, once)
                    .result,
                Err(Failure::RetryLimit {
                    last: ConflictReason::Read
                }),
            )
        },
    );
    assert_eq!(report.result, Ok(1));
    history.check(initial, committed, committed);
    assert_eq!(
        inspect::bind(&db, false)
            .unwrap()
            .run(&mut reader, once)
            .result,
        Ok(1)
    );
}

#[test]
fn aborted_and_successful_prefixes_are_opaque_after_growth() {
    checks::<Instrumented<IndividualVersions>>();
    checks::<Instrumented<Siblings>>();
}
