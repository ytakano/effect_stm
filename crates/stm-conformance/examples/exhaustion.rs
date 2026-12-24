//! Owner-side admission, explicit rebase and optional resubmission.
//! The test observer makes actual TL2 reservations exhaust after a few writes.
#![forbid(unsafe_code)]

use std::{sync::mpsc, thread};

use stm::{
    Error, Policy, Rebase, RebaseError, Report,
    containers::{Context, Failure},
};
use stm_backends::{
    Tl2,
    model::{self, Observer, Step},
};
use stm_host::{GrowthError, GrowthPolicy, GrowthStatus, Host, Manager, Resumed, run_with_growth};
use stm_workloads::explicit::{bank, dispatch as jobs};

struct Short<const LIMIT: u64>;
impl<const LIMIT: u64> Observer for Short<LIMIT> {
    const COUNTER_LIMIT: u64 = LIMIT;
    fn step(_: Step) {}
}

const ATTEMPTS: u32 = 3;

// Check per-input totals before admission. Reserve two management requests
// per growth resubmission (reserve, then publish or cancel), plus manual work.
fn bounds(owner: u32, growth: u32, attempts: u32, manual: u64) -> Option<(u64, u64, u64)> {
    let calls = u64::from(owner) + 1;
    let requests = calls.checked_mul(u64::from(growth) + 1)?;
    let management = calls
        .checked_mul(u64::from(growth))?
        .checked_mul(2)?
        .checked_add(manual)?;
    Some((
        requests,
        requests.checked_mul(attempts.into())?,
        management.checked_mul(attempts.into())?,
    ))
}

#[derive(Default, Clone, Copy)]
enum Recovery {
    #[default]
    Stop,
    RebaseOnce,
}

struct Owner {
    open: bool,
    recovery: Recovery,
}

impl Owner {
    fn notify(&mut self, report: &Report<u32>) {
        if report.result == Err(Error::VersionExhausted) {
            self.open = false;
        }
    }

    // Called once per drained period. If maintenance fails, stay stopped.
    fn after_join(
        &mut self,
        maintain: impl FnOnce() -> Result<(), RebaseError>,
    ) -> Result<(), RebaseError> {
        if !self.open && matches!(self.recovery, Recovery::RebaseOnce) {
            self.recovery = Recovery::Stop;
            maintain()?;
            self.open = true;
        }
        Ok(())
    }
}

fn fixed<B: Rebase>(recovery: Recovery, resubmit: bool) {
    let policy = Policy::max_attempts(ATTEMPTS).unwrap();
    let (requests, attempts, _) = bounds(resubmit.into(), 0, ATTEMPTS, 0).unwrap();
    let mut owner = Owner {
        open: true,
        recovery,
    };
    let mut db = bank::Stm::<B>::with_layout(bank::Layout::fixed([0u32; 3])).unwrap();
    let mut workers = [(); 3].map(|_| bank::Context::<B, 1, 1>::new());
    let mut reports = [const { None }; 3];

    // Three accepted requests, one version left. Distinct cells ensure
    // that two workers exhaust even if they race on the clock CAS.
    thread::scope(|scope| {
        let (completed, notifications) = mpsc::channel();
        for (input, cx) in workers.iter_mut().enumerate() {
            assert!(owner.open);
            let call = bank::increment::bind(&db, db.values().at(input).unwrap()).unwrap();
            let sender = completed.clone();
            scope.spawn(move || {
                let report = call.run(cx, policy);
                sender.send((input, report)).unwrap();
            });
        }
        drop(completed);
        for (input, report) in notifications {
            owner.notify(&report);
            reports[input] = Some(report);
        }
    });
    let reports = reports.map(Option::unwrap);
    let exhausted = |report: &Report<u32>| report.result == Err(Error::VersionExhausted);
    assert_eq!(reports.iter().filter(|r| exhausted(r)).count(), 2);
    assert_eq!(reports.iter().filter(|r| r.result == Ok(1)).count(), 1);
    assert!(!owner.open);
    owner.after_join(|| db.rebase()).unwrap();
    assert_eq!(owner.open, matches!(recovery, Recovery::RebaseOnce));
    let mut expected = std::array::from_fn(|i| u32::from(reports[i].result.is_ok()));

    // Resubmit just one confirmed failure, with a new handle and report.
    if owner.open && resubmit {
        let input = reports.iter().position(exhausted).unwrap();
        let call = bank::increment::bind(&db, db.values().at(input).unwrap()).unwrap();
        let next = call.run(&mut workers[input], policy);
        owner.notify(&next);
        assert_eq!(next.result, Ok(1));
        assert!(requests >= 2);
        assert!(u64::from(next.attempts) + u64::from(reports[input].attempts) <= attempts);
        expected[input] += 1;
        println!("resubmitted {input} {next:?}");
    }
    assert_eq!(db.into_values(), expected);
    println!(
        "open={} original={reports:?} values={expected:?}",
        owner.open
    );
}

fn rejected() {
    let mut owner = Owner {
        open: false,
        recovery: Recovery::RebaseOnce,
    };
    let mut store = model::tl2_locked_prefix([42]);
    let result = owner.after_join(|| Tl2::rebase(&mut store));
    assert_eq!(result, Err(RebaseError::Locked));
    assert!(!owner.open);
    assert_eq!(<Tl2 as stm::Backend>::into_values(store), [42]);
    println!("open={} maintenance={result:?}", owner.open);
}

// This fixture has only one user and manager. Enqueue and reserve consume
// both available versions. Publication must return the prepared right.
fn segmented() {
    type B = model::Tl2<Short<2>>;
    let policy = Policy::max_attempts(ATTEMPTS)
        .unwrap()
        .with_instruction_budget(4096);
    let growth = GrowthPolicy {
        max_additions: 1,
        max_resubmissions: 1,
    };
    let limits = bounds(1, growth.max_resubmissions, ATTEMPTS, 1).unwrap();
    let mut db = jobs::Stm::<B>::segmented::<32, 1, _>(Host, 0, 1 << 20).unwrap();
    let mut worker = Context::<B, 128, 128>::new();
    let mut manager = Manager::<B>::new(policy).unwrap();
    assert_eq!(
        jobs::enqueue::bind(&db, 7)
            .unwrap()
            .run(&mut worker, policy)
            .result,
        Ok(1)
    );
    let call = jobs::register::bind(&db, 13, false).unwrap();
    let stm_host::GrowthRun {
        user,
        status,
        user_counts,
        management_counts,
        ..
    } = run_with_growth(call, &mut worker, policy, &mut manager, growth);
    assert_eq!(user.result, Err(Failure::PoolExhausted));
    let GrowthStatus::Publish(failed) = status else {
        panic!("expected failed publication")
    };
    assert_eq!(failed.error, GrowthError::Stm(Error::VersionExhausted));
    assert_eq!(db.management().storage_info().unwrap().published, 0);

    // These assertions check this particular scenario. In a service, retain
    // any returned right and stay stopped if parking or resumption fails.
    failed.prepared.park().unwrap();
    db.management().try_reclaim().unwrap();
    db.rebase().unwrap();
    let Some(Resumed::Prepared(prepared)) = db.resume_growth().unwrap() else {
        panic!("missing right")
    };
    let published = prepared.publish(&mut manager);
    let resumed_attempts = published.attempts;
    published.result.unwrap();
    assert!(db.resume_growth().unwrap().is_none());
    assert_eq!(db.management().storage_info().unwrap().published, 1);

    let retry = jobs::register::bind(&db, 13, false)
        .unwrap()
        .run(&mut worker, policy);
    assert_eq!(retry.result, Ok(7));
    assert!(user_counts.attempts + u128::from(retry.attempts) <= limits.1.into());
    assert!(management_counts.attempts + u128::from(resumed_attempts) <= limits.2.into());
    println!("original={:?} published=1 resubmitted={retry:?}", user);
}

fn main() {
    type B = model::Tl2<Short<1>>;
    fixed::<B>(Recovery::default(), false);
    fixed::<B>(Recovery::RebaseOnce, false);
    fixed::<B>(Recovery::RebaseOnce, true);
    rejected();
    segmented();
}

#[test]
fn owner_scenarios() {
    main();
    #[cfg(feature = "version32")]
    fixed::<stm_backends::v32::model::Tl2<Short<1>>>(Recovery::RebaseOnce, true);
}

#[test]
fn reject_overflow_before_starting_workers() {
    assert_eq!(bounds(1, 2, 3, 1), Some((6, 18, 27)));
    assert_eq!(bounds(u32::MAX, u32::MAX, 1, 0), None);
    assert_eq!(bounds(u32::MAX, 1, u32::MAX, 0), None);
    assert_eq!(bounds(0, 1, 1, u64::MAX), None);
}
