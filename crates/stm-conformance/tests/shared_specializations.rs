//! Compare generated fixed-store specializations with full log paths.
#![forbid(unsafe_code)]

use stm::{Attempt, Backend, ConflictReason, Fault, Policy, containers::Failure};
use stm_backends::{Specialized, SsStmWithCounters, Tl2WithCounters};
use stm_spi::{AttemptAccess, AttemptLog, SpecializationDetails};

stm::stm_module! {
    pub mod sample {
        pub shared {
            left: u32 = 10,
            right: u32 = 20,
            values: [u32; 2] = [1; 2],
        }
        pub transaction sum() -> u32 {
            read(left) + read(right)
        }
        pub transaction wait_for_change(i:u32) -> u32 {
            let value = read(values[i]);
            check(value > 1);
            value
        }
        pub transaction get(i:u32) -> u32 {
            read(values[i])
        }
        pub transaction add(i:u32,j:u32,amount:u32) -> u32 {
            let next = read(values[i]) + amount;
            write(values[j],next);
            next
        }
        pub transaction replace(x:u32) -> u32 {
            write(left,x);
            write(right,x + 1);
            x
        }
        pub transaction duplicate(i:u32,j:u32)->u32 {
            read(values[i]) + read(values[j])
        }
    }
}

fn policy() -> Policy {
    Policy::max_attempts(2).unwrap()
}

fn matrix<B: Backend>(tl2: bool, pf: bool, ro: bool, rw: bool) {
    use sample::*;
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    let p = policy();
    assert_eq!(sum::bind(&db).unwrap().run(&mut cx, p).result, Ok(30));
    let counts = cx.specialization_details().unwrap();
    assert_eq!(counts.attempts, 1);
    assert_eq!(counts.prefetches, u64::from(pf));
    assert_eq!(counts.prefetched_words, 2 * u64::from(pf));
    assert_eq!(counts.read_only, u64::from(ro));
    assert_eq!(counts.unlogged_reads, 2 * u64::from(ro && tl2));
    assert_eq!(counts.read_registrations, 2 - counts.unlogged_reads);
    // The two fixed words share a head, so the second read does not
    // extend a grouped SS-STM snapshot even without prefetching.
    assert_eq!(
        counts.rechecked_versions,
        u64::from(!pf && !tl2 && !B::ID.contains("grouped"))
    );
    assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(0));
    assert_eq!(
        cx.specialization_details(),
        Some(SpecializationDetails::default())
    );

    let change = |i, j, x, cx: &mut Context<B>| add::bind(&db, i, j, x).unwrap().run(cx, p).result;
    assert_eq!(change(0, 0, 1, &mut cx), Ok(2));
    let counts = cx.specialization_details().unwrap();
    assert_eq!(
        (counts.single_reads, counts.single_writes),
        (rw.into(), rw.into())
    );
    assert_eq!(
        (counts.single_read_hints, counts.single_write_hints),
        (rw.into(), rw.into())
    );
    assert_eq!(counts.self_validations, u64::from(tl2 && rw));
    assert_eq!(counts.read_registrations, 1);
    let totals = cx.take_counters().unwrap();
    assert_eq!(totals.cas_attempts, Some(if tl2 { 2 } else { 1 }));
    if tl2 {
        // The ordinary self-lock path probes the read and the owner.
        // RW checks the hint too, plus a separate lock entry when grouped.
        let extra = u64::from(rw) + u64::from(rw && B::ID.contains("grouped"));
        assert_eq!(totals.scanned_entries, Some(2 + extra));
    }

    // A dynamic destination can be different. A fast read does not
    // authorize a fast write, nor removal of the validation obligation.
    assert_eq!(change(0, 1, 3, &mut cx), Ok(5));
    let counts = cx.specialization_details().unwrap();
    assert_eq!(
        (counts.single_read_hints, counts.single_write_hints),
        (rw.into(), rw.into())
    );
    assert_eq!((counts.single_writes, counts.self_validations), (0, 0));
    assert_eq!(counts.rechecked_versions, 1);
    if tl2 {
        let scans = cx.take_counters().unwrap().scanned_entries;
        assert_eq!(scans, Some(1 + u64::from(rw)));
    }
    assert_eq!(
        change(1, 0, u32::MAX, &mut cx),
        Err(Failure::Stm(Fault::Arithmetic))
    );
    assert_eq!(
        change(0, 2, 1, &mut cx),
        Err(Failure::Stm(Fault::OutOfBounds))
    );
    assert_eq!(
        replace::bind(&db, u32::MAX).unwrap().run(&mut cx, p).result,
        Err(Failure::Stm(Fault::Arithmetic))
    );
    assert_eq!(sum::bind(&db).unwrap().run(&mut cx, p).result, Ok(30));
    assert_eq!(get::bind(&db, 1).unwrap().run(&mut cx, p).result, Ok(5));

    let mut short = Context::<B, 1, 0>::new();
    let both = |i, j| duplicate::bind(&db, i, j).unwrap();
    assert_eq!(
        both(0, 1).run(&mut short, p).result,
        Err(Failure::Stm(Fault::ReadFull))
    );
    assert_eq!(both(0, 0).run(&mut short, p).result, Ok(4));
    assert_eq!(short.specialization_details().unwrap().unlogged_reads, 0);
    assert_eq!(
        add::bind(&db, 1, 1, 1).unwrap().run(&mut short, p).result,
        Err(Failure::Stm(Fault::WriteFull))
    );
    assert_eq!(get::bind(&db, 1).unwrap().run(&mut short, p).result, Ok(5));
    assert_eq!(change(0, 0, 1, &mut cx), Ok(3));
    assert_eq!(db.into_values().values, [3, 5]);
}

#[test]
fn shared_executor_selects_independent_paths_and_preserves_failures() {
    fn tl2<B: Backend>() {
        matrix::<Specialized<B, false, false, false>>(true, false, false, false);
        matrix::<Specialized<B, false, true, false>>(true, false, true, false);
        matrix::<Specialized<B, false, false, true>>(true, false, false, true);
        matrix::<Specialized<B, true, true, true>>(true, false, true, true);
    }
    fn ss<B: Backend>() {
        matrix::<Specialized<B, false, false, false>>(false, false, false, false);
        matrix::<Specialized<B, true, false, false>>(false, true, false, false);
        matrix::<Specialized<B, false, true, false>>(false, false, true, false);
        matrix::<Specialized<B, false, false, true>>(false, false, false, true);
        matrix::<Specialized<B, false, true, true>>(false, false, true, true);
        matrix::<Specialized<B, true, true, true>>(false, true, true, true);
    }
    tl2::<Tl2WithCounters>();
    ss::<SsStmWithCounters>();
    #[cfg(feature = "version-groups")]
    {
        tl2::<stm_backends::GroupedTl2WithCounters<sample::__VersionGroups>>();
        ss::<stm_backends::GroupedSsStmWithCounters<sample::__VersionGroups>>();
    }
}

#[test]
fn private_search_context_reports_aborted_and_committed_read_only_work() {
    use stm_workloads::search::{Context, Stm, distance};
    fn check<B: Backend>(tl2: bool, ro: bool) {
        let db = Stm::<B>::new().unwrap();
        let mut cx = Context::<B>::new();
        let p = policy().with_instruction_budget(distance::K);
        // One vertex in the unfinished search, then the four reachable vertices.
        let partial = distance::bind(&db, 0, 3, 1).unwrap().run(&mut cx, p);
        assert_eq!(partial.result, Err(Failure::Limit));
        let full = distance::bind(&db, 0, 3, 4).unwrap().run(&mut cx, p);
        assert_eq!(full.result, Ok(2));
        let d = cx.specialization_details().unwrap();
        assert_eq!(d.attempts, 2);
        assert_eq!(d.read_only, u64::from(ro) * (1 + u64::from(tl2)));
        assert_eq!(d.unlogged_reads, 5 * u64::from(ro && tl2));
        assert_eq!(d.read_registrations + d.unlogged_reads, 5);
        assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(0));
        assert_eq!(
            cx.specialization_details(),
            Some(SpecializationDetails::default())
        );
    }
    check::<Specialized<SsStmWithCounters, false, false, false>>(false, false);
    check::<Specialized<SsStmWithCounters, true, true, true>>(false, true);
    check::<Specialized<Tl2WithCounters, false, false, false>>(true, false);
    check::<Specialized<Tl2WithCounters, false, true, true>>(true, true);
}

fn races<B: Backend>()
where
    for<'a> B::Tx<'a, 2, 2, 2>: AttemptLog,
{
    let db = B::init([60, 40]);
    // A direct SPI caller cannot elide the capacity limit.
    let mut small = B::scratch::<1, 0>();
    let mut restricted = B::begin(&db, &mut small).unwrap();
    restricted.begin_read_only(true);
    assert_eq!(restricted.read(0), Ok(60));
    assert_eq!(restricted.read(1), Err(Fault::ReadFull));
    restricted.abort();
    let mut reader = B::scratch::<2, 2>();
    let mut rival = B::scratch::<2, 2>();
    let mut update = |slot, value| {
        let mut tx = B::begin(&db, &mut rival).unwrap();
        tx.write(slot, value).unwrap();
        tx.commit().unwrap();
    };
    let mut tx = B::begin(&db, &mut reader).unwrap();
    tx.begin_read_only(true);
    assert_eq!(tx.read_single(0), Ok(60));
    assert_eq!(tx.read_count(), 0);
    assert_eq!(tx.write_after_single(0, 0), Err(Fault::WriteFull));
    update(1, 70);
    assert_eq!(tx.read(1), Err(Fault::Conflict(ConflictReason::Read)));
    tx.abort();
    let mut tx = B::begin(&db, &mut reader).unwrap();
    tx.begin_read_only(false);
    assert_eq!(tx.read_single(1), Ok(70));
    assert_eq!(tx.read_count(), 1);
    assert_eq!(tx.access().unwrap().read_slot(0), Some(1));
    tx.abort();

    let mut tx = B::begin(&db, &mut reader).unwrap();
    assert_eq!(tx.read_single(0), Ok(60));
    update(0, 30);
    tx.write_after_single(0, 61).unwrap();
    assert_eq!(
        tx.commit(),
        Err(Fault::Conflict(ConflictReason::Validation))
    );
    assert_eq!(
        B::specialization_details(&reader).unwrap().self_validations,
        1
    );
    let mut tx = B::begin(&db, &mut reader).unwrap();
    assert_eq!(tx.read_single(0), Ok(30));
    tx.write_after_single(0, 31).unwrap();
    assert_eq!(tx.read_single(0), Ok(31));
    assert_eq!(tx.read_single(1), Ok(70));
    update(1, 69);
    assert_eq!(
        tx.commit(),
        Err(Fault::Conflict(ConflictReason::Validation))
    );
    assert_eq!(
        B::specialization_details(&reader).unwrap().self_validations,
        1
    );
    let mut tx = B::begin(&db, &mut reader).unwrap();
    assert_eq!(tx.read_single(0), Ok(30));
    tx.write_after_single(0, 31).unwrap();
    tx.commit().unwrap();
    assert_eq!(B::into_values(db), [31, 69]);
}

#[test]
fn tl2_specializations_check_snapshots_and_restore_stale_self_locks() {
    races::<Tl2WithCounters>();
    #[cfg(feature = "version-groups")]
    races::<stm_backends::GroupedTl2WithCounters<sample::__VersionGroups>>();
}

#[test]
fn a_read_only_waiter_keeps_the_dependency_and_wakes_on_the_matching_write() {
    use sample::*;
    use stm::{WaitPolicy, WaitPoll};
    type B = Specialized<Tl2WithCounters, false, true, true>;
    let db = Stm::<B>::new()
        .unwrap()
        .with_waiters::<1, _>(stm_host::HostWaitPort::new());
    let mut reader = Context::<B>::new();
    let mut writer = Context::<B>::new();
    let waiting = wait_for_change::bind(&db, 0).unwrap();
    let WaitPoll::Pending(handle) =
        waiting.poll(&mut reader, policy(), WaitPolicy::max_resubmissions(2))
    else {
        panic!("missing dependency");
    };
    assert_eq!(
        add::bind(&db, 0, 0, 1)
            .unwrap()
            .run(&mut writer, policy())
            .result,
        Ok(2)
    );
    let WaitPoll::Ready(report) = handle.resume() else {
        panic!("matching write did not wake the reader");
    };
    assert_eq!(report.error, None);
    assert_eq!(report.last.unwrap().result, Ok(2));
    let d = reader.specialization_details().unwrap();
    assert_eq!(d.unlogged_reads, 0);
    assert_eq!(d.read_registrations, d.attempts);
    assert_eq!(d.read_only, d.attempts);
}
