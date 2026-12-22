//! Follow terminal writer-ID failures through generated calls and host management.
#![forbid(unsafe_code)]

use std::sync::atomic::AtomicU32;
#[cfg(feature = "version64")]
use std::sync::atomic::AtomicU64;
use stm::{
    Backend, Error, Fault, Policy, Report, SegmentedError,
    containers::{Context, Failure},
};
use stm_backends::{
    Dcotl, Dctl,
    model::{self, FixedFixture, Observer, SegmentFixture, Step},
};
use stm_host::{Counts, GrowthError, GrowthPolicy, GrowthStatus, Host, Manager, run_with_growth};
use stm_workloads::{
    dispatch,
    explicit::{bank, dispatch as jobs, seglist},
};

thread_local! {
    static RACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// Each fixture starts with five IDs for the application and one for
// the competitor. The private issuers are never reset.
struct Issuer<const OVERWRITE: bool>;
impl<const OVERWRITE: bool> Observer for Issuer<OVERWRITE> {
    fn writer_ids_32() -> Option<&'static AtomicU32> {
        static IDS: [AtomicU32; 2] = [const { AtomicU32::new(u32::MAX - 6) }; 2];
        Some(&IDS[usize::from(OVERWRITE)])
    }

    #[cfg(feature = "version64")]
    fn writer_ids_64() -> Option<&'static AtomicU64> {
        static IDS: [AtomicU64; 2] = [const { AtomicU64::new(u64::MAX - 6) }; 2];
        Some(&IDS[usize::from(OVERWRITE)])
    }

    fn defer_writer_id() -> bool {
        RACE.get()
    }

    fn step(step: Step) {
        if RACE.take() {
            // The first observed step is the deferred ID load. Issue the
            // last ID before the pending CAS, forcing a real begin conflict.
            if let Step::Load(_) = step {
                let _ = model::Dctl::<Self>::scratch::<0, 0>();
            }
            #[cfg(feature = "version64")]
            if let Step::Load64(_) = step {
                let _ = model::DctlWide::<Self>::scratch::<0, 0>();
            }
        }
    }
}

const GROW: GrowthPolicy = GrowthPolicy {
    max_additions: 1,
    max_resubmissions: 1,
};
const SINGLE: Counts = Counts {
    attempts: 1,
    conflicts: 0,
};

fn check<B: SegmentFixture>() {
    let p = Policy::max_attempts(4)
        .unwrap()
        .with_instruction_budget(4096);
    let mut db = bank::Stm::<B>::with_layout(bank::Layout::fixed([0u32])).unwrap();
    let queue = dispatch::Stm::<B>::new().unwrap();
    let mut growing = jobs::Stm::<B>::segmented::<32, 1, _>(Host, 0, 1 << 20).unwrap();
    let mut worker = bank::Context::<B, 1, 1>::new();
    let mut list_worker = seglist::Context::<B, 32, 32>::new();
    let mut queued = dispatch::Context::<B>::new();
    let mut issued = Context::<B, 128, 128>::new();
    let mut manager = Manager::<B>::new(p).unwrap();
    RACE.set(true);

    let mut blocked = bank::Context::<B, 1, 1>::new();
    let failure = Report {
        result: Err(Error::WriterIdExhausted),
        attempts: 1,
        conflicts: 0,
    };
    let increment = |db: &bank::Stm<B, 1>, cx: &mut _| {
        bank::increment::bind(db, db.values().at(0).unwrap())
            .unwrap()
            .run(cx, p)
    };

    assert_eq!(
        increment(&db, &mut blocked),
        Report {
            result: failure.result,
            attempts: 2,
            conflicts: 1
        }
    );
    assert_eq!(increment(&db, &mut blocked), failure);
    assert_eq!(increment(&db, &mut worker).result, Ok(1));
    db.rebase().unwrap();
    assert_eq!(increment(&db, &mut blocked), failure);
    assert_eq!(increment(&db, &mut worker).result, Ok(2));
    assert_eq!(db.into_values()[0], 2);

    let mut list = seglist::Stm::<B>::with_layout(stm_host::segmented(
        seglist::List::new().initial_segments(1).byte_budget(4096),
    ))
    .unwrap();
    let push =
        || seglist::push::bind(&list, list.nodes(), seglist::Record { left: 7, right: 7 }).unwrap();
    let failed = push().run(&mut seglist::Context::<B, 32, 32>::new(), p);
    assert_eq!(
        failed.result,
        Err(SegmentedError::Stm(Error::WriterIdExhausted))
    );
    assert_eq!((failed.attempts, failed.conflicts), (1, 0));
    assert_eq!(push().run(&mut list_worker, p).result, Ok(7));
    list.rebase().unwrap();

    let enqueue = dispatch::enqueue::bind(&queue, 42).unwrap();
    let r = enqueue.run(&mut dispatch::Context::<B>::new(), p);
    assert_eq!(r.result, Err(Failure::Stm(Fault::WriterIdExhausted)));
    assert_eq!((r.attempts, r.conflicts, r.reasons), (1, 0, [0; 5]));
    assert_eq!(
        dispatch::enqueue::bind(&queue, 42)
            .unwrap()
            .run(&mut queued, p)
            .result,
        Ok(1)
    );

    let mut unavailable = Manager::<B>::new(p).unwrap();
    let register = || jobs::register::bind(&growing, 13, false).unwrap();
    let run = run_with_growth(
        register(),
        &mut Context::<B, 128, 128>::new(),
        p,
        &mut manager,
        GROW,
    );
    assert!(matches!(run.status, GrowthStatus::Complete));
    assert_eq!(run.user.result, Err(Failure::Stm(Fault::WriterIdExhausted)));
    assert_eq!(run.user.shortage, None);
    assert_eq!(
        (run.user_counts, run.management_counts),
        (SINGLE, Counts::default())
    );
    assert_eq!((run.additions, run.resubmissions), (0, 0));

    assert_eq!(
        jobs::enqueue::bind(&growing, 7)
            .unwrap()
            .run(&mut issued, p)
            .result,
        Ok(1)
    );
    let run = run_with_growth(register(), &mut issued, p, &mut unavailable, GROW);
    assert_eq!(run.user.result, Err(Failure::PoolExhausted));
    assert!(matches!(
        run.user.shortage,
        Some(SegmentedError::PoolExhausted { required: 1, .. })
    ));
    assert!(matches!(
        run.status,
        GrowthStatus::Reserve(GrowthError::Stm(Error::WriterIdExhausted))
    ));
    assert_eq!((run.user_counts, run.management_counts), (SINGLE, SINGLE));
    assert_eq!((run.additions, run.resubmissions), (0, 0));
    assert_eq!(growing.management().storage_info().unwrap().published, 0);
    assert_eq!(
        jobs::first::bind(&growing)
            .unwrap()
            .run(&mut issued, p)
            .result,
        Ok(7)
    );

    // Switching to an issued manager needs no parking or maintenance.
    let done = run_with_growth(register(), &mut issued, p, &mut manager, GROW);
    assert!(matches!(done.status, GrowthStatus::Complete));
    assert_eq!(done.user.result, Ok(7));
    assert_eq!((done.additions, done.resubmissions), (1, 1));
    assert_eq!(
        done.management_counts.attempts,
        2 + done.management_counts.conflicts
    );
    assert_eq!(done.user_counts.attempts, 2 + done.user_counts.conflicts);
    growing.rebase().unwrap();
    assert!(growing.resume_growth().unwrap().is_none());
    assert_eq!(
        jobs::lookup::bind(&growing, 7)
            .unwrap()
            .run(&mut issued, p)
            .result,
        Ok(13)
    );
}

#[test]
fn id_exhaustion_terminates_the_user_or_management_request_that_failed() {
    check::<<Dctl as FixedFixture>::Instrumented<Issuer<false>>>();
    check::<<Dcotl as FixedFixture>::Instrumented<Issuer<true>>>();
    #[cfg(feature = "version64")]
    {
        check::<<stm_backends::DctlWide as FixedFixture>::Instrumented<Issuer<false>>>();
        check::<<stm_backends::DcotlWide as FixedFixture>::Instrumented<Issuer<true>>>();
    }
}
