//! Insert one element at index 64 of a 128-element array with one spare slot.
#![forbid(unsafe_code)]

use stm::Policy;
use stm_backends::{SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SsStmWithCounters};

stm::stm_module! {
    pub mod tx {
        pub transaction insert(a: Array<129, u32>, value: u32) -> u32 {
            let mut moved = 0;
            for j in 0..64 {
                let i = 127 - j;
                write(a[i + 1], read(a[i]));
                moved = moved + 1;
            }
            write(a[64], value);
            moved
        }
    }
}

fn main() {
    let mut expected: [u32; 129] = std::array::from_fn(|i| i as u32 + 1);
    expected[128] = 0;
    let db = tx::Stm::<SsStmWithCounters>::with_layout(tx::Layout::fixed(expected)).unwrap();
    let mut cx = tx::Context::<_, 64, 65>::new();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(tx::insert::K);
    let report = tx::insert::bind(&db, db.values().slice(0).unwrap(), 999)
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!(
        (report.attempts, report.conflicts, report.result),
        (1, 0, Ok(64))
    );
    expected.copy_within(64..128, 65);
    expected[64] = 999;
    assert_eq!(db.into_values(), expected);

    let d = cx.scan_details().unwrap();
    let counts = cx.take_counters().unwrap();
    let cas = counts.cas_attempts.unwrap();
    let m = 64_u64;
    // All reads are distinct and cover the 64 mask bits exactly once.
    assert_eq!((d.slot_first, d.slot_hits, d.slot.entries), (m, 0, 0));
    assert_eq!(
        (d.position_hits, d.rereads, d.loop_prepared, d.prefetched),
        (0, 0, 0, 0)
    );
    // At step j the read and write both scan j pending writes. Insertion scans m.
    assert_eq!(d.pending.entries, m * (m - 1) + m);
    // The first destination is new. The rest scan 1 through m reads, in order.
    assert_eq!(d.link.entries, m * (m + 1) / 2);
    assert_eq!(d.revalidate.entries, m * (m - 1) / 2);
    assert_eq!((d.finalize.entries, cas), (m, m + 1));
    assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
    assert_eq!(d.scanned_entries(), 2 * m * m + m);

    // ss_position,ss_ordered,ss_loop_prefetch,m,pending_entries,link_entries,slot_entries,revalidate_entries,finalize_entries,position_hits,rereads,loop_prepared,prefetched,cas_attempts,scanned_entries
    println!(
        "{},{},{},{m},{},{},{},{},{},{},{},{},{},{cas},{}",
        u8::from(SS_POSITION),
        u8::from(SS_ORDERED),
        u8::from(SS_LOOP_PREFETCH),
        d.pending.entries,
        d.link.entries,
        d.slot.entries,
        d.revalidate.entries,
        d.finalize.entries,
        d.position_hits,
        d.rereads,
        d.loop_prepared,
        d.prefetched,
        d.scanned_entries()
    );
}
