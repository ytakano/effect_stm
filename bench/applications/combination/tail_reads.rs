//! Immediately revisit each newly appended read after a truncated first pass.
#![forbid(unsafe_code)]

use std::{hint::black_box, time::Instant};
use stm::{Backend, Policy};
use stm_backends::{
    SS_COMPACT, SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SsStm, SsStmWithCounters,
};

const M: usize = 64;
const N: usize = M + 1;
const REQUESTS: u32 = 5000;

stm::stm_module! {
    pub mod tx {
        pub transaction adjacent(a: Array<65, u32>, n: u32, stop: u32) -> u32 {
            let mut first = 0;
            for i in 0..bounded(n, 65) {
                let pair = read(a[i]) + read(a[i]);
                if i == stop { break; }
                first = first + pair;
            }
            let mut total = first;
            for i in 0..bounded(n, 65) {
                total = total + read(a[i]) + read(a[i]);
            }
            total
        }
    }
}

fn run<B: Backend>(requests: u32, timed: bool) -> (u64, u128, tx::Context<B, N, 0>) {
    let initial: [u32; N] = std::array::from_fn(|i| i as u32 + 1);
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
    let mut cx = tx::Context::<B, N, 0>::new();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(tx::adjacent::K);
    let request = || tx::adjacent::bind(&db, db.values().slice(0).unwrap(), N as u32, 0).unwrap();
    let mut checksum = 0;
    let start = timed.then(Instant::now);
    for _ in 0..requests {
        let report = black_box(request()).run(&mut cx, policy);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        checksum += u64::from(report.result.unwrap());
    }
    let elapsed = start.map_or(0, |t| t.elapsed().as_nanos());
    assert_eq!(db.into_values(), initial);
    assert_eq!(checksum, u64::from(requests) * (N * (N + 1)) as u64);
    (checksum, elapsed, cx)
}

fn main() {
    let (requests, checksum, metrics) = match std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [arg] if arg == "diag" => {
            let (checksum, _, mut cx) = run::<SsStmWithCounters>(1, false);
            let d = cx.scan_details().unwrap();
            let counts = cx.take_counters().unwrap();
            assert_eq!(counts.cas_attempts, Some(0));
            assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
            assert_eq!((d.slot_first, d.slot_hits), (65, 67));
            let metrics = format!(
                r#""position_hits":{},"revalidate":{},"link":{},"pending":{},"loop_prepared":{},"prefetched":{},"cas_attempts":0,"slot":{},"rereads":{},"scanned_entries":{}"#,
                d.position_hits,
                d.revalidate.entries,
                d.link.entries,
                d.pending.entries,
                d.loop_prepared,
                d.prefetched,
                d.slot.entries,
                d.rereads,
                d.scanned_entries()
            );
            (1, checksum, metrics)
        }
        [] => {
            run::<SsStm>(256, false);
            let (checksum, elapsed, _) = run::<SsStm>(REQUESTS, true);
            (REQUESTS, checksum, format!(r#""elapsed_ns":{elapsed}"#))
        }
        _ => panic!("usage: tail_reads [diag]"),
    };
    println!(
        r#"{{"case":"adjacent","m":{M},"compact":{SS_COMPACT},"ordered":{SS_ORDERED},"position":{SS_POSITION},"loop_prefetch":{SS_LOOP_PREFETCH},"requests":{requests},"checksum":{checksum},{metrics}}}"#
    );
}
