//! Validate matching and reversed reservation passes with and without ordered writes.
#![forbid(unsafe_code)]

// CSV columns: ss_position,ss_ordered,first_descending,descending,m,pending_entries,link_entries,position_hits,cas_attempts,grid_sum
use stm_backends::{SS_ORDERED, SS_POSITION, SsStmWithCounters as B};
use stm_spi::{Attempt, Backend};

const WORDS: usize = 216;

fn probe(m: usize, first_descending: bool, descending: bool) {
    let mut initial = [0u32; 3 * WORDS];
    let mut expected = initial;
    for i in 0..m {
        let grid = if first_descending { m - 1 - i } else { i };
        initial[WORDS + i] = grid as u32;
        initial[2 * WORDS + i] = (i + 1) as u32;
        expected[grid] = (i + 1) as u32;
    }
    expected[WORDS..].copy_from_slice(&initial[WORDS..]);
    let db = B::init(initial);
    let mut scratch = B::scratch::<{ 3 * WORDS }, WORDS>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    let mut cursor = tx.read_prefix_len();
    for i in 0..m {
        let grid = tx.read(WORDS + i).unwrap() as usize;
        let mask = tx.read(2 * WORDS + i).unwrap();
        assert_eq!(tx.read(grid).unwrap() & mask, 0);
    }
    let reverse = first_descending != descending;
    for step in 0..m {
        // Reverse the entire key/mask/grid triplet on the second pass.
        let i = if reverse { m - 1 - step } else { step };
        let mut last = usize::MAX;
        let grid = tx
            .read_revisit_at(WORDS + i, &mut cursor, &mut last)
            .unwrap() as usize;
        let mask = tx
            .read_revisit_at(2 * WORDS + i, &mut cursor, &mut last)
            .unwrap();
        let old = tx.read_revisit_at(grid, &mut cursor, &mut last).unwrap();
        tx.write_revisit(grid, old | mask, last).unwrap();
    }
    tx.commit().unwrap();
    let values = B::into_values(db);
    assert_eq!(values, expected);
    let sum: u32 = values[..WORDS].iter().sum();
    let d = B::scan_details(&scratch).unwrap();
    let counts = B::take_counters(&mut scratch).unwrap();
    let m = m as u64;
    // With ordered writes, only descending grid accesses scan earlier writes.
    let pending = match (SS_ORDERED, descending) {
        (false, _) => 2 * m * (m - 1),
        (true, true) => m * (m - 1),
        (true, false) => 0,
    };
    let links = if SS_ORDERED { m } else { 3 * m * (m + 1) / 2 };
    assert_eq!(d.pending.entries, pending);
    assert_eq!(d.link.entries, links);
    // A reversal leaves only the middle triplet in place for odd lengths.
    let aligned = if reverse { m % 2 } else { m };
    assert_eq!(d.position_hits, if SS_POSITION { 3 * aligned } else { 0 });
    assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
    assert_eq!(counts.cas_attempts, Some(m));
    assert_eq!(u64::from(sum), m * (m + 1) / 2);
    println!(
        "{},{},{},{},{m},{},{},{},{},{sum}",
        u8::from(SS_POSITION),
        u8::from(SS_ORDERED),
        u8::from(first_descending),
        u8::from(descending),
        d.pending.entries,
        d.link.entries,
        d.position_hits,
        counts.cas_attempts.unwrap()
    );
}

fn main() {
    for (first_descending, descending) in [(false, false), (true, true), (false, true)] {
        for m in [1, 4, 16, 64, 216] {
            probe(m, first_descending, descending);
        }
    }
}
