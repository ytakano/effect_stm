//! The same generated requests drive a short clock twice in place,
//! then two fresh clocks with just two full-width advances left.

use super::*;
use stm_backends::model::{Observer, Step};

struct Short<const LIMIT: u64>;
impl<const LIMIT: u64> Observer for Short<LIMIT> {
    const COUNTER_LIMIT: u64 = LIMIT;
    fn step(_: Step) {}
}

#[derive(Clone, Copy)]
enum Advance {
    Publication,
    Conflict,
    Priority,
}

// Successful and failed CAS attempts, validations, scanned entries.
type Counts = [u64; 3];

fn counters(diagnostics: bool, [cas, validations, scans]: Counts) -> Option<Counters> {
    diagnostics.then_some(Counters {
        cas_attempts: Some(cas),
        validations: Some(validations),
        scanned_entries: Some(scans),
    })
}

fn retry(result: Result<u32, Error>, conflicts: u32) -> Report<u32> {
    Report {
        result,
        attempts: 1 + conflicts,
        conflicts,
    }
}

fn exercise<B: FixedFixture, const NEAR: bool>(
    advance: Advance,
    diagnostics: bool,
    before: Counts,
    after: Counts,
) {
    let mut cx = bank::Context::<Boundary<B, NEAR>, 1, 1>::new();
    let mut peer = bank::Context::<Boundary<B, NEAR>, 1, 1>::new();
    let policy = Policy::max_attempts(4).unwrap();
    let mut x = 10;
    let mut db =
        bank::Stm::<Boundary<B, NEAR>>::with_layout(bank::Layout::fixed::<u32, 1>([x])).unwrap();
    for cycle in 0..2 {
        if NEAR && cycle == 1 {
            assert_eq!(db.into_values(), [x]);
            db = bank::Stm::<Boundary<B, NEAR>>::with_layout(bank::Layout::fixed([x])).unwrap();
        }
        let increment = |cx: &mut _| {
            bank::increment::bind(&db, db.values().at(0).unwrap())
                .unwrap()
                .run(cx, policy)
        };
        let exhausted = Err(Error::VersionExhausted);
        match advance {
            Advance::Publication => {
                assert_eq!(increment(&mut cx), once(Ok(x + 1)));
                assert_eq!(increment(&mut cx), once(Ok(x + 2)));
                assert_eq!(increment(&mut cx), once(exhausted));
                x += 2;
            }
            Advance::Conflict => {
                // A peer writing at the same tick forces one read conflict.
                // The second handover takes the final tick. Its retry can
                // validate but must restore the previous writer on failure.
                assert_eq!(increment(&mut cx), once(Ok(x + 1)));
                assert_eq!(increment(&mut peer), retry(Ok(x + 2), 1));
                assert_eq!(increment(&mut cx), retry(exhausted, 1));
                x += 2;
            }
            Advance::Priority => {
                // Two upgrades lose to a live reader. The third cannot
                // obtain a rank. No rank is needed after the reader leaves.
                RIVAL.set(Rival::Reader);
                let report = increment(&mut cx);
                RIVAL.set(Rival::None);
                assert_eq!(report, retry(exhausted, 2));
            }
        }
        let read = bank::read_one::bind(&db, db.values().at(0).unwrap()).unwrap();
        assert_eq!(read.run(&mut cx, policy), once(Ok(x)));
        if matches!(advance, Advance::Priority) {
            assert_eq!(increment(&mut cx), once(Ok(x + 1)));
            x += 1;
        }

        db.rebase().unwrap();
        assert_eq!(
            cx.take_counters(),
            counters(diagnostics, before),
            "{}",
            B::ID
        );
        if matches!(advance, Advance::Conflict) {
            assert_eq!(peer.take_counters(), counters(diagnostics, [2, 1, 2]));
        }
        let next = bank::increment::bind(&db, db.values().at(0).unwrap()).unwrap();
        x += 1;
        assert_eq!(next.run(&mut cx, policy), once(Ok(x)));
        // Advance even the contention-driven clocks once before preventive
        // maintenance. The upgrade must lose to the reader, not run out
        // of ranks. The peer must publish successfully at its new tick.
        match advance {
            Advance::Publication => (),
            Advance::Conflict => {
                let next = bank::increment::bind(&db, db.values().at(0).unwrap()).unwrap();
                x += 1;
                assert_eq!(next.run(&mut peer, policy), retry(Ok(x), 1));
            }
            Advance::Priority => {
                let next = bank::increment::bind(&db, db.values().at(0).unwrap()).unwrap();
                RIVAL.set(Rival::Reader);
                let report = next.run(&mut cx, Policy::max_attempts(1).unwrap());
                RIVAL.set(Rival::None);
                assert_eq!(
                    report,
                    Report {
                        result: Err(Error::RetryLimit {
                            last: ConflictReason::WriteLock
                        }),
                        attempts: 1,
                        conflicts: 1,
                    }
                );
            }
        }
        db.rebase().unwrap();
        if matches!(advance, Advance::Conflict) {
            assert_eq!(peer.take_counters(), counters(diagnostics, [2, 1, 2]));
        }
        assert_eq!(
            cx.take_counters(),
            counters(diagnostics, after),
            "{}",
            B::ID
        );
        assert_eq!(cx.take_counters(), counters(diagnostics, [0; 3]));
    }
    assert_eq!(db.into_values(), [x]);
}

fn both<B: FixedFixture, const LIMIT: u64>(
    advance: Advance,
    diagnostics: bool,
    before: Counts,
    after: Counts,
) {
    exercise::<B::Instrumented<Short<LIMIT>>, false>(advance, diagnostics, before, after);
    exercise::<B, true>(advance, diagnostics, before, after);
}

#[test]
fn ss_stm_exhaustion_and_preventive_rebase() {
    fn check<B: FixedFixture>() {
        // The observer limit is the largest even per-cell version.
        both::<B, 4>(Advance::Publication, false, [0; 3], [0; 3]);
    }
    check::<stm_backends::SsStm>();
    check::<stm_backends::SsStmBase>();
    #[cfg(feature = "version32")]
    {
        check::<stm_backends::v32::SsStm>();
        check::<stm_backends::v32::SsStmBase>();
    }
}

#[test]
fn publication_exhaustion() {
    use Advance::Publication;
    // TL2 locks and reserves separately. Exhaustion precedes validation.
    both::<Tl2, 2>(Publication, false, [5, 2, 4], [2, 1, 2]);
    both::<Tl2WithCounters, 2>(Publication, true, [5, 2, 4], [2, 1, 2]);
    // NOrec takes only the sequence, with no interfering commits.
    both::<Norec, 4>(Publication, false, [2, 0, 0], [1, 0, 0]);
    both::<NorecWithCounters, 4>(Publication, true, [2, 0, 0], [1, 0, 0]);
    #[cfg(feature = "version32")]
    {
        both::<stm_backends::v32::Tl2, 2>(Publication, false, [5, 2, 4], [2, 1, 2]);
        both::<stm_backends::v32::Tl2WithCounters, 2>(Publication, true, [5, 2, 4], [2, 1, 2]);
        both::<stm_backends::v32::Norec, 4>(Publication, false, [2, 0, 0], [1, 0, 0]);
        both::<stm_backends::v32::NorecWithCounters, 4>(Publication, true, [2, 0, 0], [1, 0, 0]);
    }
    // Multiverse checks each read and scans eight slots per publication.
    both::<Multiverse, 6>(Publication, false, [2, 4, 16], [1, 1, 8]);
    both::<MultiverseWithCounters, 6>(Publication, true, [2, 4, 16], [1, 1, 8]);
    #[cfg(feature = "version32")]
    {
        both::<stm_backends::v32::Multiverse, 6>(Publication, false, [2, 4, 16], [1, 1, 8]);
        both::<stm_backends::v32::MultiverseWithCounters, 6>(
            Publication,
            true,
            [2, 4, 16],
            [1, 1, 8],
        );
    }
}

#[test]
fn conflict_clock_exhaustion() {
    use Advance::Conflict;
    // Two acquired writer locks and one tick, both validations run.
    both::<Dctl, 3>(Conflict, false, [3, 2, 4], [1, 1, 2]);
    both::<DctlWithCounters, 3>(Conflict, true, [3, 2, 4], [1, 1, 2]);
    both::<Dcotl, 3>(Conflict, false, [3, 2, 4], [1, 1, 2]);
    both::<DcotlWithCounters, 3>(Conflict, true, [3, 2, 4], [1, 1, 2]);
    #[cfg(feature = "version32")]
    {
        both::<stm_backends::v32::Dctl, 3>(Conflict, false, [3, 2, 4], [1, 1, 2]);
        both::<stm_backends::v32::DctlWithCounters, 3>(Conflict, true, [3, 2, 4], [1, 1, 2]);
        both::<stm_backends::v32::Dcotl, 3>(Conflict, false, [3, 2, 4], [1, 1, 2]);
        both::<stm_backends::v32::DcotlWithCounters, 3>(Conflict, true, [3, 2, 4], [1, 1, 2]);
    }
}

#[test]
fn priority_exhaustion() {
    use Advance::Priority;
    // Five admissions, four writer claims, two ranks, four polls per rank.
    // After maintenance, one successful upgrade and one ranked conflict.
    both::<TwoPlsf, 3>(Priority, false, [11, 0, 8], [5, 0, 4]);
    both::<TwoPlsfWithCounters, 3>(Priority, true, [11, 0, 8], [5, 0, 4]);
    #[cfg(feature = "version32")]
    {
        both::<stm_backends::v32::TwoPlsf, 3>(Priority, false, [11, 0, 8], [5, 0, 4]);
        both::<stm_backends::v32::TwoPlsfWithCounters, 3>(Priority, true, [11, 0, 8], [5, 0, 4]);
    }
}

#[cfg(feature = "version32")]
#[test]
fn oversized_test_ceilings_preserve_real_limits() {
    use stm_backends::v32::{Norec, Tl2};
    // A ceiling that fits the word can still exceed the TL2 lock encoding.
    // A larger one must not be truncated to the low bits of a sequence.
    type WideTl2 = <Tl2 as FixedFixture>::Instrumented<Short<0xffff_ffff>>;
    type WideNorec = <Norec as FixedFixture>::Instrumented<Short<0x1_0000_0001>>;
    exercise::<WideTl2, true>(Advance::Publication, false, [5, 2, 4], [2, 1, 2]);
    exercise::<WideNorec, true>(Advance::Publication, false, [2, 0, 0], [1, 0, 0]);
}
