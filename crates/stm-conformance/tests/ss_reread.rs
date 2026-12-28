//! Exercise the generated calls with a real backend and observable scan counts.
#![forbid(unsafe_code)]

use stm::{Error, Policy};
use stm_backends::{
    SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SS_REREAD, SS_SELECTIVE, SsStmWithCounters as B,
};

stm::stm_module! {
    pub mod tx {
        pub transaction pair(a: Array<8, u32>, b: Array<8, u32>, i: u32) -> u32 {
            read(a[i]) + read(b[i]) + read(a[i])
        }

        pub transaction until_zero(a: Array<65, u32>, n: u32) -> u32 {
            let mut sum = 0;
            for i in 0..bounded(n, 65) {
                let value = read(a[i]);
                if value == 0 { break; }
                sum = sum + value;
            }
            sum
        }

        pub transaction change(keys: Array<8, u32>, table: Array<8, u32>, n: u32, add: u32) -> u32 {
            let mut sum = 0;
            for i in 0..bounded(n, 8) {
                let key = read(keys[i]);
                let value = read(table[key]);
                if value == 0 { break; }
                sum = sum + value;
            }
            if sum == 0 { return 0; }
            let mut changed = 0;
            for i in 0..bounded(n, 8) {
                let key = read(keys[i]);
                let value = read(table[key]);
                write(table[key], value + add);
                changed = changed + 1;
            }
            sum + changed
        }
    }
}

const INITIAL: [u32; 16] = [2, 4, 7, 0, 1, 5, 3, 6, 5, 7, 13, 11, 17, 23, 29, 31];

fn policy() -> Policy {
    Policy::max_attempts(2).unwrap()
}

#[test]
fn aliases_need_one_entry_even_on_a_predicted_first_read() {
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(INITIAL)).unwrap();
    let mut cx = tx::Context::<_, 1, 0>::new();
    let call = |base| {
        tx::pair::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().slice(base).unwrap(),
            1,
        )
        .unwrap()
    };
    let report = call(8).run(&mut cx, policy());
    assert_eq!(report.result, Err(Error::ReadFull));
    assert_eq!((report.attempts, report.conflicts), (1, 0));
    cx.take_counters().unwrap();
    assert_eq!(call(0).run(&mut cx, policy()).result, Ok(12));
    let d = cx.scan_details().unwrap();
    assert_eq!((d.slot_first, d.slot_hits), (1, 2));
    // Only the third access repeats an argument. The second alias is dynamic.
    assert_eq!(
        d.rereads,
        u64::from(SS_REREAD) + u64::from(SS_REREAD || SS_SELECTIVE)
    );
    assert_eq!(d.revalidate.calls, 3 - d.rereads);
    assert_eq!(db.into_values(), INITIAL);
}

#[test]
fn failed_second_pass_discards_pending_writes_and_reuses_the_same_log() {
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(INITIAL)).unwrap();
    let mut cx = tx::Context::<_, 10, 4>::new();
    let call = |n, delta| {
        tx::change::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().slice(8).unwrap(),
            n,
            delta,
        )
        .unwrap()
    };
    for (n, delta, fault) in [
        (9, 0, Error::OutOfBounds),
        (6, 1, Error::ReadFull),
        (5, 1, Error::WriteFull),
        (4, u32::MAX - 13, Error::Arithmetic),
    ] {
        let report = call(n, delta).run(&mut cx, policy());
        assert_eq!(report.result, Err(fault));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(0));
    }
    assert_eq!(call(4, 1).run(&mut cx, policy()).result, Ok(70));
    let d = cx.scan_details().unwrap();
    assert_eq!((d.slot_first, d.slot_hits), (8, 8));
    assert_eq!(d.position_hits, if SS_POSITION { 8 } else { 0 });
    assert_eq!(d.slot.entries, if SS_POSITION { 8 } else { 36 });
    assert_eq!(
        d.rereads,
        if SS_REREAD || SS_SELECTIVE || SS_POSITION {
            8
        } else {
            0
        }
    );
    let prefetched = if SS_LOOP_PREFETCH { 8 } else { 0 };
    assert_eq!(
        (d.loop_prepared, d.predictions, d.prefetched),
        (prefetched, prefetched / 2, prefetched)
    );
    assert_eq!(d.revalidate.calls, 16 - d.rereads - d.prefetched);
    assert_eq!(
        d.revalidate.entries,
        (8 - d.rereads) * 8 + if SS_LOOP_PREFETCH { 0 } else { 28 }
    );
    assert_eq!(d.finalize.calls, 1);
    let counters = cx.take_counters().unwrap();
    assert_eq!(counters.cas_attempts, Some(4));
    assert_eq!(counters.scanned_entries, Some(d.scanned_entries()));
    let mut expected = INITIAL;
    for i in [2, 4, 7, 0] {
        expected[8 + i] += 1;
    }
    assert_eq!(db.into_values(), expected);
}

#[test]
fn duplicate_keys_shift_the_cursor_and_buffered_values_still_win() {
    let mut initial = INITIAL;
    initial[1] = initial[0];
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
    let mut cx = tx::Context::<_, 7, 3>::new();
    let request = tx::change::bind(
        &db,
        db.values().slice(0).unwrap(),
        db.values().slice(8).unwrap(),
        4,
        2,
    )
    .unwrap();
    assert_eq!(request.run(&mut cx, policy()).result, Ok(66));
    let d = cx.scan_details().unwrap();
    // The second access to the repeated destination reads its pending write.
    // After that, positions are wrong until the end of the second pass.
    assert_eq!((d.slot_first, d.slot_hits), (7, 8));
    assert_eq!(d.position_hits, if SS_POSITION { 3 } else { 0 });
    // Even the two later misses report the actual positions for linking.
    assert_eq!(d.link.entries, if SS_ORDERED { 3 } else { 2 + 5 + 7 });
    let mut expected = initial;
    expected[10] += 4;
    expected[15] += 2;
    expected[8] += 2;
    assert_eq!(db.into_values(), expected);
}

#[test]
fn pending_scans_depend_on_write_capacity_and_destination_order() {
    // Each iteration visits the key, reads the table and writes the table.
    // Without a shortcut all three operations scan every previous write.
    const PER_ACCESS: u64 = 1 + 2 + 3;
    const FULL: u64 = 3 * PER_ACCESS;

    fn check<const W: usize>(keys: [u32; 4], ordered_scans: u64) {
        let mut initial = INITIAL;
        initial[3] = 3;
        initial[8..12].copy_from_slice(&keys);
        let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
        let mut cx = tx::Context::<_, 8, W>::new();
        // Keep keys above every destination so only descending table accesses
        // require a pending scan once the maximum slot is tracked.
        let call = tx::change::bind(
            &db,
            db.values().slice(8).unwrap(),
            db.values().slice(0).unwrap(),
            4,
            1,
        )
        .unwrap();
        assert_eq!(call.run(&mut cx, policy()).result, Ok(20));
        let scans = cx.scan_details().unwrap();
        assert_eq!(
            scans.pending.entries,
            if SS_ORDERED { ordered_scans } else { FULL }
        );
        assert_eq!(
            scans.link.entries,
            if SS_ORDERED { 4 } else { 2 + 4 + 6 + 8 }
        );
        for word in &mut initial[..4] {
            *word += 1;
        }
        assert_eq!(db.into_values(), initial);
    }
    check::<15>([0, 1, 2, 3], FULL);
    check::<16>([0, 1, 2, 3], 0);
    check::<16>([3, 2, 1, 0], 2 * PER_ACCESS);
}

#[test]
fn an_early_exit_can_turn_a_predicted_revisit_into_a_new_observation() {
    let mut initial = INITIAL;
    initial[12] = 0;
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
    let run = |cx: &mut tx::Context<B, 7, 4>, n| {
        tx::change::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().slice(8).unwrap(),
            n,
            1,
        )
        .unwrap()
        .run(cx, policy())
    };
    let mut cx = tx::Context::new();
    let report = run(&mut cx, 4);
    assert_eq!(report.result, Err(Error::ReadFull));
    assert_eq!((report.attempts, report.conflicts), (1, 0));
    assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(0));
    assert_eq!(run(&mut cx, 3).result, Ok(16));
    let d = cx.scan_details().unwrap();
    assert_eq!((d.slot_first, d.slot_hits), (6, 4));
    assert_eq!(d.position_hits, if SS_POSITION { 4 } else { 0 });
    // The third destination is a new observation on the second pass.
    assert_eq!(d.link.entries, if SS_ORDERED { 3 } else { 2 + 4 + 6 });
    let mut expected = initial;
    for i in [2, 4, 7] {
        expected[8 + i] += 1;
    }
    assert_eq!(db.into_values(), expected);
}

#[test]
fn the_last_budget_debit_can_cancel_the_entire_second_pass() {
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(INITIAL)).unwrap();
    let mut cx = tx::Context::<_, 16, 8>::new();
    let call = || {
        tx::change::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().slice(8).unwrap(),
            8,
            1,
        )
        .unwrap()
    };
    let short = policy().with_instruction_budget(tx::change::K - 1);
    let failed = call().run(&mut cx, short);
    assert_eq!(failed.result, Err(Error::Budget));
    assert_eq!((failed.attempts, failed.conflicts), (1, 0));
    let d = cx.scan_details().unwrap();
    assert_eq!((d.link.calls, d.finalize.calls), (8, 0));
    assert_eq!((d.loop_prepared, d.predictions, d.prefetched), (0, 0, 0));
    assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(0));
    let exact = policy().with_instruction_budget(tx::change::K);
    assert_eq!(call().run(&mut cx, exact).result, Ok(144));
    let mut expected = INITIAL;
    for word in &mut expected[8..] {
        *word += 1;
    }
    assert_eq!(db.into_values(), expected);
}

#[test]
fn an_unused_prediction_cannot_raise_an_index_error_or_claim_capacity() {
    let mut initial = INITIAL;
    initial[10] = 0;
    initial[1] = u32::MAX;
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
    let mut cx = tx::Context::<_, 4, 0>::new();
    for n in [8, 0, 1] {
        let call = tx::change::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().slice(8).unwrap(),
            n,
            0,
        )
        .unwrap();
        let report = call.run(&mut cx, policy());
        assert_eq!(report.result, Ok(0));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        let d = cx.scan_details().unwrap();
        let reads = if n == 0 { 0 } else { 2 };
        assert_eq!(d.slot_first, reads);
        assert_eq!(d.prefetched, if SS_LOOP_PREFETCH { reads } else { 0 });
        if SS_LOOP_PREFETCH && n == 8 {
            assert_eq!((d.loop_prepared, d.predictions), (3, 2));
        }
        cx.take_counters().unwrap();
    }
    assert_eq!(db.into_values(), initial);
}

#[test]
fn a_scan_that_can_break_grows_only_after_consuming_a_complete_prefix() {
    for (consumed, prepared, extensions, entries) in [
        (1, 16, 0, 0),
        (16, 16, 0, 0),
        (17, 32, 1, 16),
        (32, 32, 1, 16),
        (33, 64, 2, 48),
        (64, 64, 2, 48),
        (65, 65, 3, 112),
    ] {
        let mut initial = [1; 65];
        initial[consumed - 1] = 0;
        let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
        let mut cx = tx::Context::<_, 65, 0>::new();
        let call = || tx::until_zero::bind(&db, db.values().slice(0).unwrap(), 65).unwrap();
        let n = consumed as u64;
        if consumed == 1 {
            // A short actual path may finish under the metered policy.
            let metered = policy().with_instruction_budget(tx::until_zero::K - 1);
            assert_eq!(call().run(&mut cx, metered).result, Ok(0));
            assert_eq!(cx.scan_details().unwrap().loop_prepared, 0);
            cx.take_counters().unwrap();
        }
        let full = policy().with_instruction_budget(tx::until_zero::K);
        assert_eq!(call().run(&mut cx, full).result, Ok(n as u32 - 1));
        let d = cx.scan_details().unwrap();
        assert_eq!(d.slot_first, n);
        if SS_LOOP_PREFETCH {
            assert_eq!((d.prefetched, d.loop_prepared), (n, prepared));
            assert_eq!(
                (d.loop_extensions, d.revalidate.calls),
                (extensions, extensions)
            );
            assert_eq!(d.revalidate.entries, entries);
        } else {
            assert_eq!(
                (d.prefetched, d.loop_prepared, d.loop_extensions),
                (0, 0, 0)
            );
            assert_eq!(d.revalidate.entries, n * (n - 1) / 2);
        }
        assert_eq!(db.into_values(), initial);
    }
}
