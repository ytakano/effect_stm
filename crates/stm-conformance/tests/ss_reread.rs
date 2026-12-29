//! Exercise the generated calls with a real backend and observable scan counts.
#![forbid(unsafe_code)]

use stm::{Error, Policy};
use stm_backends::SsStmWithCounters as B;

stm::stm_module! {
    pub mod tx {
        pub transaction pair(a: Array<8, u32>, b: Array<8, u32>, i: u32) -> u32 {
            read(a[i]) + read(b[i]) + read(a[i])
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
    // One initial validation. The dynamic alias and the repeated
    // argument each match the same retained entry.
    let counters = cx.take_counters().unwrap();
    assert_eq!(counters.validations, Some(1));
    assert_eq!(counters.scanned_entries, Some(2));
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
    let counters = cx.take_counters().unwrap();
    assert_eq!(counters.cas_attempts, Some(4));
    assert_eq!(counters.validations, Some(8 + 1));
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
    // The second write sees the first pending value. The duplicate
    // shifts later predictions, but only seven slots extend the snapshot.
    let counters = cx.take_counters().unwrap();
    assert_eq!(counters.validations, Some(7 + 1));
    assert_eq!(counters.cas_attempts, Some(3));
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
        // Extending the snapshot scans 0..7 entries, each revisit and
        // each link inspects one position, and commit visits all eight.
        let base = 28 + 8 + 4 + 8;
        let counters = cx.take_counters().unwrap();
        assert_eq!(counters.scanned_entries, Some(base + ordered_scans));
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
    // The third key and destination are fresh observations on pass two.
    assert_eq!(cx.take_counters().unwrap().validations, Some(6 + 1));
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
    assert_eq!(cx.take_counters().unwrap().cas_attempts, Some(0));
    let exact = policy().with_instruction_budget(tx::change::K);
    assert_eq!(call().run(&mut cx, exact).result, Ok(144));
    let mut expected = INITIAL;
    for word in &mut expected[8..] {
        *word += 1;
    }
    assert_eq!(db.into_values(), expected);
}
