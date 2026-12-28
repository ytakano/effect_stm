//! Generated version groups must preserve logical slots, failures and retry behavior.

#![cfg(feature = "version-groups")]
#![forbid(unsafe_code)]

use std::{
    cell::Cell,
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
    time::Duration,
};
use stm::{Backend, BranchWrites, ConflictReason, Fault, Policy, containers::Failure};
use stm_backends::{
    GroupedSsStm, GroupedSsStmWithCounters, GroupedSsStmWithCountersFor, SsStm, SsStmWithCounters,
    model::{FixedFixture, Observer, Step},
};
use stm_spi::VersionGroups;

fn heads<M: VersionGroups, const N: usize>() -> [usize; N] {
    let store = GroupedSsStm::<M>::init([0; N]);
    core::array::from_fn(|i| store.version_head(i).unwrap())
}

// Use the generated description without constructing this large store.
stm::stm_module! {
    pub mod large {
        pub shared { x: [u32; 100_000_000], y: [u32; 100_000_000] }

        pub transaction put(i: u32) -> u32 {
            write(x[i], 1);
            write(y[i], 2);
            0
        }
    }
}

#[test]
fn large_arrays_need_one_descriptor_for_all_rows() {
    assert_eq!(large::FIXED_CELLS, 200_000_000);
    assert_eq!(large::__VersionGroups::FIXED, &[]);
    let families = large::__VersionGroups::FAMILIES;
    assert_eq!(families.len(), 1);
    assert_eq!(families[0].rows, 100_000_000);
    assert_eq!(families[0].columns, [(0, 1), (100_000_000, 1)]);
}

// Seventeen physical cells per record. Two wide sums keep the indexed
// read-modify-writes within the DSL register bound and exercise both words
// of a value. The final addition can fail after sixteen buffered writes.
macro_rules! accumulators {
    ($($coord:ident => $delta:tt),+) => {
        stm::stm_module! {
            pub mod sums {
                pub shared {
                    count: [u32; 3] = [0; 3],
                    $($coord: [u32; 3] = [0; 3],)+
                    wide_a: [u64; 3] = [0; 3],
                    wide_b: [u64; 3] = [0; 3],
                    last: [u32; 3] = [0; 3],
                }

                pub transaction contribute(i: u32, amount: u32) -> u32 {
                    write(count[i], read(count[i]) + 1);
                    $(write($coord[i], read($coord[i]) + $delta);)+
                    write(wide_a[i], read(wide_a[i]) + 0x0000_000e_0000_000du64);
                    write(wide_b[i], read(wide_b[i]) + 0x0000_0010_0000_000fu64);
                    write(last[i], read(last[i]) + amount);
                    read(count[i])
                }

                pub transaction tail(i: u32) -> u32 {
                    read(last[i])
                }
            }
        }

        fn image(v: sums::Values) -> [[u32; 3]; 17] {
            [
                v.count, $(v.$coord,)+
                v.wide_a.map(|n| n as u32), v.wide_a.map(|n| (n >> 32) as u32),
                v.wide_b.map(|n| n as u32), v.wide_b.map(|n| (n >> 32) as u32),
                v.last,
            ]
        }
    };
}

accumulators!(
    x0 => 2, x1 => 3, x2 => 4, x3 => 5, x4 => 6,
    x5 => 7, x6 => 8, x7 => 9, x8 => 10, x9 => 11,
    x10 => 12
);

type Grouped = GroupedSsStm<sums::__VersionGroups>;

fn policy() -> Policy {
    Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(sums::contribute::K)
}

fn check_image(v: sums::Values, counts: [u32; 3], last: [u32; 3]) {
    let rows = image(v);
    for (i, column) in rows[..16].iter().enumerate() {
        assert_eq!(*column, counts.map(|n| n * (i as u32 + 1)));
    }
    assert_eq!(rows[16], last);
}

#[test]
fn buffered_failures_preserve_the_complete_image_and_context() {
    fn exercise<B: Backend>() {
        let db = sums::Stm::<B>::new().unwrap();
        let mut cx = sums::Context::<B>::new();
        let add = |i, amount| sums::contribute::bind(&db, i, amount).unwrap();
        assert_eq!(add(1, 7).run(&mut cx, policy()).result, Ok(1));

        let short = policy().with_instruction_budget(sums::contribute::K - 1);
        for (call, limits, fault) in [
            (add(1, u32::MAX), policy(), Fault::Arithmetic),
            (add(3, u32::MAX), policy(), Fault::OutOfBounds),
            (add(2, 9), short, Fault::Budget),
        ] {
            let report = call.run(&mut cx, limits);
            assert_eq!(report.result, Err(Failure::Stm(fault)));
            assert_eq!((report.attempts, report.conflicts), (1, 0));
        }
        assert_eq!(add(1, 4).run_metered(&mut cx, policy()).result, Ok(2));
        assert_eq!(add(2, 5).run(&mut cx, policy()).result, Ok(1));
        check_image(db.into_values(), [0, 2, 1], [0, 11, 5]);
    }

    let mut expected = [0, 1, 2].repeat(12);
    expected.extend([0, 0, 1, 1, 2, 2].repeat(2));
    expected.extend([0, 1, 2]);
    assert_eq!(
        heads::<sums::__VersionGroups, { sums::FIXED_CELLS }>().as_slice(),
        expected
    );
    exercise::<SsStm>();
    exercise::<Grouped>();
}

#[test]
fn sharing_a_version_does_not_share_log_capacity() {
    fn exercise<B: Backend, const R: usize, const W: usize>(fault: Fault) {
        let db = sums::Stm::<B>::new().unwrap();
        let mut cx = sums::Context::<B, R, W>::new();
        let add = sums::contribute::bind(&db, 0, 9).unwrap();
        let report = add.run(&mut cx, policy());
        assert_eq!(report.result, Err(Failure::Stm(fault)));
        assert_eq!(report.attempts, 1);
        let tail = sums::tail::bind(&db, 0).unwrap();
        assert_eq!(tail.run(&mut cx, policy()).result, Ok(0));
        check_image(db.into_values(), [0; 3], [0; 3]);
    }

    exercise::<SsStm, 16, 17>(Fault::ReadFull);
    exercise::<Grouped, 16, 17>(Fault::ReadFull);
    exercise::<SsStm, 17, 16>(Fault::WriteFull);
    exercise::<Grouped, 17, 16>(Fault::WriteFull);
}

struct Identity;
impl VersionGroups for Identity {}

#[test]
fn unhinted_updates_validate_and_acquire_once_per_distinct_group() {
    fn counts<M: VersionGroups>() -> (u64, u64) {
        type B<M> = GroupedSsStmWithCounters<M>;
        let db = sums::Stm::<B<M>>::new().unwrap();
        let mut cx = sums::Context::<B<M>>::new();
        let call = sums::contribute::bind(&db, 2, 4).unwrap();
        assert_eq!(call.run(&mut cx, policy()).result, Ok(1));
        let stats = cx.take_counters().unwrap();
        check_image(db.into_values(), [0, 0, 1], [0, 0, 4]);
        (stats.validations.unwrap(), stats.cas_attempts.unwrap())
    }

    // One pass per new group, including the first empty pass, and one
    // final pass. Each distinct written group needs one successful CAS.
    assert_eq!(counts::<Identity>(), (18, 17));
    assert_eq!(counts::<sums::__VersionGroups>(), (2, 1));
}

// Pause only the reader, between a non-head value load and its version
// check. Neither worker needs a scheduler callback during publication.
thread_local! {
    static PAUSE: Cell<Option<(SyncSender<()>, Receiver<()>)>> = const { Cell::new(None) };
}

struct OneUpdate;
impl Observer for OneUpdate {
    const COUNTER_LIMIT: u64 = 2;

    fn step(step: Step) {
        if let Step::Candidate(..) = step
            && let Some((ready, resume)) = PAUSE.take()
        {
            let _ = ready.try_send(());
            let _ = resume.recv_timeout(Duration::from_secs(10));
        }
    }
}

#[test]
fn a_concurrent_update_invalidates_a_non_head_read_and_rebase_preserves_values() {
    fn exercise<B: FixedFixture>() {
        let mut db = sums::Stm::<B>::new().unwrap();
        let mut cx = sums::Context::<B>::new();
        let add = |db: &sums::Stm<B>, cx: &mut sums::Context<B>| {
            sums::contribute::bind(db, 1, 8).unwrap().run(cx, policy())
        };
        thread::scope(|scope| {
            let db = &db;
            let (ready, paused) = sync_channel(1);
            let (resume, wait) = sync_channel(1);
            let reader = scope.spawn(move || {
                let mut cx = sums::Context::<B>::new();
                let call = sums::tail::bind(db, 1).unwrap();
                PAUSE.set(Some((ready, wait)));
                let report = call.run(&mut cx, Policy::max_attempts(1).unwrap());
                assert_eq!((report.attempts, report.conflicts), (1, 1));
                assert_eq!(
                    report.result,
                    Err(Failure::RetryLimit {
                        last: ConflictReason::Read,
                    })
                );
                assert_eq!(call.run(&mut cx, policy()).result, Ok(8));
            });
            paused.recv_timeout(Duration::from_secs(10)).unwrap();
            let update = add(db, &mut cx);
            resume.send(()).unwrap();
            reader.join().unwrap();
            assert_eq!(update.result, Ok(1));
        });

        let failed = add(&db, &mut cx);
        assert_eq!(failed.result, Err(Failure::Stm(Fault::VersionExhausted)));
        assert_eq!(failed.attempts, 1);
        db.rebase().unwrap();
        assert_eq!(add(&db, &mut cx).result, Ok(2));
        check_image(db.into_values(), [0, 2, 0], [0, 16, 0]);
    }

    exercise::<<SsStm as FixedFixture>::Instrumented<OneUpdate>>();
    exercise::<<Grouped as FixedFixture>::Instrumented<OneUpdate>>();
}

macro_rules! triples {
    ($name:ident $($extra:tt)*) => {
        stm::stm_module! {
            pub mod $name {
                pub shared {
                    count: [u32; 3] = [0; 3],
                    x: [u32; 3] = [0; 3],
                    y: [u32; 3] = [0; 3],
                }

                pub transaction put(i: u32) -> u32 {
                    write(count[i], 1);
                    write(x[i], 2);
                    write(y[i], 3);
                    read(x[i])
                }

                pub transaction peek(i: u32, j: u32) -> u32 {
                    read(count[i]) + read(x[j])
                }

                $($extra)*
            }
        }
    };
}

triples!(original);

triples! {
    edited
    pub transaction choose(first: bool) -> u32 {
        or_else({
            write(count[1], 4);
            check(first);
            read(count[1])
        }, {
            write(count[2], 5);
            read(count[1])
        })
    }
}

#[test]
fn additional_writers_split_only_the_affected_rows_and_rollback_the_left_arm() {
    fn exercise<B: Backend>()
    where
        for<'a> B::Tx<'a, { edited::FIXED_CELLS }, { edited::READ_BOUND }, { edited::WRITE_BOUND }>:
            BranchWrites,
    {
        let db = edited::Stm::<B>::new().unwrap();
        let mut cx = edited::Context::<B>::new();
        let policy = Policy::max_attempts(1).unwrap();
        for i in 0..3 {
            let put = edited::put::bind(&db, i).unwrap();
            assert_eq!(put.run(&mut cx, policy).result, Ok(2));
        }
        let right = edited::choose::bind(&db, false).unwrap();
        assert_eq!(right.run(&mut cx, policy).result, Ok(1));
        let left = edited::choose::bind(&db, true).unwrap();
        assert_eq!(left.run(&mut cx, policy).result, Ok(4));
        let peek = edited::peek::bind(&db, 2, 1).unwrap();
        assert_eq!(peek.run(&mut cx, policy).result, Ok(7));
        let values = db.into_values();
        assert_eq!(values.count, [1, 4, 5]);
        assert_eq!(values.x, [2; 3]);
        assert_eq!(values.y, [3; 3]);
    }

    assert_eq!(
        heads::<original::__VersionGroups, { original::FIXED_CELLS }>(),
        [0, 1, 2, 0, 1, 2, 0, 1, 2]
    );
    assert_eq!(
        heads::<edited::__VersionGroups, { edited::FIXED_CELLS }>(),
        [0, 1, 2, 0, 4, 5, 0, 4, 5]
    );
    exercise::<SsStm>();
    exercise::<GroupedSsStm<edited::__VersionGroups>>();
}

stm::stm_module! {
    pub mod mixed {
        pub struct Point { x: u32, y: u32, z: u32 }

        pub shared {
            points: [Point; 2] = [Point { x: 0, y: 0, z: 0 }; 2],
            a: [u32; 2] = [0; 2],
            b: [u32; 2] = [0; 2],
            left: u32 = 0,
            right: u32 = 0,
            unused: u32 = 0,
            bias: u32 = 1,
            low: u32 = 0,
            high: u32 = 0,
        }

        pub transaction replace(i: u32) -> u32 {
            write(points[i], Point { x: 2, y: 3, z: 4 });
            read(points[i].z)
        }

        pub transaction adjust(i: u32) -> u32 {
            write(points[i].x, 5);
            let p = read(points[i]);
            p.x + p.y + p.z
        }

        pub transaction separate(i: u32, j: u32) -> u32 {
            write(a[i], 6);
            write(b[j], 7);
            read(a[j]) + read(b[i])
        }

        pub transaction either(first: bool) -> u32 {
            if first {
                write(left, 8);
                return read(right);
            }
            write(right, 9);
            read(left)
        }

        pub transaction both() -> u32 {
            read(left) + read(right) + read(bias)
        }

        pub transaction set_range(lo: u32, hi: u32) -> u32 {
            write(low, lo);
            write(high, hi);
            hi - lo
        }

        pub transaction extended(i: u32) -> u32 {
            read(high) - read(low) + read(a[i]) + read(b[i])
        }
    }
}

#[test]
fn whole_and_field_writes_distinguish_aliases_indices_and_conditional_paths() {
    fn exercise<B: Backend>() {
        let db = mixed::Stm::<B>::new().unwrap();
        let mut cx = mixed::Context::<B>::new();
        let policy = Policy::max_attempts(1).unwrap();
        let replace = mixed::replace::bind(&db, 1).unwrap();
        let adjust = mixed::adjust::bind(&db, 1).unwrap();
        assert_eq!(replace.run(&mut cx, policy).result, Ok(4));
        assert_eq!(adjust.run(&mut cx, policy).result, Ok(12));

        let separate = mixed::separate::bind(&db, 1, 0).unwrap();
        assert_eq!(separate.run(&mut cx, policy).result, Ok(0));
        let invalid = mixed::separate::bind(&db, 0, 2).unwrap();
        assert_eq!(
            invalid.run(&mut cx, policy).result,
            Err(Failure::Stm(Fault::OutOfBounds))
        );
        for (first, other) in [(true, 0), (false, 8)] {
            let call = mixed::either::bind(&db, first).unwrap();
            assert_eq!(call.run(&mut cx, policy).result, Ok(other));
        }
        let both = mixed::both::bind(&db).unwrap();
        assert_eq!(both.run(&mut cx, policy).result, Ok(18));
        let values = db.into_values();
        assert_eq!(values.a, [0, 6]);
        assert_eq!(values.b, [7, 0]);
        assert_eq!(values.points.map(|p| [p.x, p.y, p.z]), [[0; 3], [5, 3, 4]]);
    }

    // Each record's y and z fields form a group. The range forms another.
    assert_eq!(
        heads::<mixed::__VersionGroups, { mixed::FIXED_CELLS }>(),
        [0, 1, 1, 3, 4, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 14]
    );
    exercise::<SsStm>();
    exercise::<GroupedSsStm<mixed::__VersionGroups>>();
}

#[test]
fn grouped_stores_preserve_direct_read_hints_and_extend_the_snapshot() {
    fn exercise<B: Backend>(extended_scans: u64) {
        let db = mixed::Stm::<B>::new().unwrap();
        let mut cx = mixed::Context::<B>::new();
        let policy = Policy::max_attempts(1).unwrap();
        let both = mixed::both::bind(&db).unwrap();
        assert_eq!(both.run(&mut cx, policy).result, Ok(1));
        let direct = cx.take_counters().unwrap();
        assert_eq!(direct.validations, Some(0));
        assert_eq!(direct.scanned_entries, Some(0));

        let range = mixed::set_range::bind(&db, 3, 8).unwrap();
        assert_eq!(range.run(&mut cx, policy).result, Ok(5));
        let separate = mixed::separate::bind(&db, 0, 0).unwrap();
        assert_eq!(separate.run(&mut cx, policy).result, Ok(13));
        cx.take_counters().unwrap();

        let extended = mixed::extended::bind(&db, 0).unwrap();
        assert_eq!(extended.run(&mut cx, policy).result, Ok(18));
        let stats = cx.take_counters().unwrap();
        assert_eq!(stats.validations, Some(2));
        assert_eq!(stats.scanned_entries, Some(extended_scans));
    }

    // Two dynamic reads extend the hinted prefix. Distinct versions cost
    // 2 + 3 scans. Siblings need one lookup followed by 1 + 2 scans.
    exercise::<SsStmWithCounters>(5);
    exercise::<GroupedSsStmWithCounters<Identity>>(5);
    exercise::<GroupedSsStmWithCounters<mixed::__VersionGroups>>(4);
}

stm::stm_module! {
    pub mod pass_rows {
        pub shared {
            left: [u32; 2] = [0; 2],
            right: [u32; 2] = [0; 2],
        }

        pub transaction change(i: u32) -> u32 {
            write(left[i], 3);
            write(right[i], 4);
            0
        }

        pub transaction add(i: u32, delta: u32) -> u32 {
            let old = read(right[i]) + read(left[i]);
            write(left[i], delta);
            write(right[i], read(right[i]) + delta);
            old
        }

        pub transaction scan(n: u32) -> u32 {
            for i in 0..bounded(n, 2) {
                if read(right[i]) != 0 { return i; }
                write(left[i], 1);
                write(right[i], 2);
            }
            n
        }
    }
}

#[test]
fn overflow_after_a_reread_preserves_both_words_and_resets_diagnostics() {
    use pass_rows::*;
    fn exercise<B: Backend>(grouped: bool) {
        let db = Stm::<B>::new().unwrap();
        let mut cx = Context::<B>::new();
        let policy = Policy::max_attempts(2).unwrap();
        assert_eq!(
            change::bind(&db, 0).unwrap().run(&mut cx, policy).result,
            Ok(0)
        );
        cx.take_counters().unwrap();
        let call = add::bind(&db, 0, u32::MAX).unwrap();
        let report = call.run(&mut cx, policy);
        assert_eq!(report.result, Err(Failure::Stm(Fault::Arithmetic)));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        let d = cx.scan_details().unwrap();
        assert_eq!((d.slot_first, d.slot_hits), (2, 1));
        assert_eq!(d.rereads, u64::from(!grouped && stm_backends::SS_REREAD));
        assert_eq!(d.group_hits, if grouped { 2 } else { 0 });
        let totals = cx.take_counters().unwrap();
        assert_eq!(totals.scanned_entries, Some(d.scanned_entries()));
        assert_eq!(totals.cas_attempts, Some(0));
        assert_eq!(cx.scan_details(), Some(Default::default()));
        let next = add::bind(&db, 0, 2).unwrap();
        assert_eq!(next.run_metered(&mut cx, policy).result, Ok(7));
        let final_values = db.into_values();
        assert_eq!((final_values.left, final_values.right), ([2, 0], [6, 0]));
    }
    exercise::<SsStmWithCounters>(false);
    exercise::<GroupedSsStmWithCountersFor<__VersionGroups, true>>(true);
}

#[test]
fn a_conflict_during_a_bounded_pass_discards_earlier_rows_and_retries() {
    struct PauseOnSecond;
    impl Observer for PauseOnSecond {
        fn step(step: Step) {
            if let Step::Candidate(3, ..) = step {
                OneUpdate::step(step);
            }
        }
    }
    use pass_rows::*;
    type Counted = GroupedSsStmWithCountersFor<__VersionGroups, true>;
    type B = <Counted as FixedFixture>::Instrumented<PauseOnSecond>;
    assert_eq!(heads::<__VersionGroups, 4>(), [0, 1, 0, 1]);
    let db = Stm::<B>::new().unwrap();
    thread::scope(|scope| {
        let db = &db;
        let (ready, paused) = sync_channel(1);
        let (resume, wait) = sync_channel(1);
        let scanner = scope.spawn(move || {
            PAUSE.set(Some((ready, wait)));
            let mut cx = Context::<B>::new();
            let call = scan::bind(db, 2).unwrap();
            let report = call.run(&mut cx, Policy::max_attempts(2).unwrap());
            assert_eq!(
                (report.result, report.attempts, report.conflicts),
                (Ok(1), 2, 1)
            );
            let d = cx.scan_details().unwrap();
            assert_eq!((d.slot_first, d.group_first), (4, 4));
            assert_eq!((d.slot_hits, d.group_hits), (0, 0));
            assert_eq!((d.slot_collisions, d.group_collisions), (0, 0));
            assert_eq!(
                cx.take_counters().unwrap().scanned_entries,
                Some(d.scanned_entries())
            );
            assert_eq!(cx.scan_details(), Some(Default::default()));
            assert_eq!(call.run(&mut cx, policy()).result, Ok(0));
        });
        paused.recv_timeout(Duration::from_secs(10)).unwrap();
        let mut cx = Context::<B>::new();
        let writer = change::bind(db, 1).unwrap().run(&mut cx, policy());
        resume.send(()).unwrap();
        assert_eq!(writer.result, Ok(0));
        scanner.join().unwrap();
    });
    let values = db.into_values();
    assert_eq!((values.left, values.right), ([1, 3], [2, 4]));
}
