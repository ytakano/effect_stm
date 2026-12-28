//! Single-worker indirect updates. Run with "diag" for one counted request per case.
#![forbid(unsafe_code)]

use std::{hint::black_box, time::Instant};
use stm::{Backend, Policy};
use stm_backends::{
    SS_COMPACT, SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SsStm, SsStmWithCounters,
};

const M: usize = 64;
const N: usize = M * 2;
const REQUESTS: u32 = 5000;

stm::stm_module! {
    pub mod tx {
        pub transaction update(keys: Array<64, u32>, data: Array<64, u32>, n: u32, stop: u32) -> u32 {
            let mut first = 0;
            for i in 0..bounded(n, 64) {
                let key = read(keys[i]);
                let value = read(data[key]);
                if i == stop { break; }
                first = first + value;
            }
            let mut total = first;
            for i in 0..bounded(n, 64) {
                let key = read(keys[i]);
                let value = read(data[key]);
                write(data[key], value + 1);
                total = total + value;
            }
            total
        }
    }
}

fn initial(case: &str) -> [u32; N] {
    let mut values = [0; N];
    for i in 0..M {
        values[i] = (i + 1) as u32;
        values[M + i] = match case {
            "ascending" | "break" | "shuffled" => i,
            "descending" => M - 1 - i,
            // Each block revisits two destinations before moving on to new ones.
            "duplicate" => (i / 4) * 2 + i % 2,
            _ => unreachable!(),
        } as u32;
    }
    if case == "shuffled" {
        let mut seed = 12345u32;
        for i in (1..M).rev() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            values.swap(M + i, M + ((seed >> 16) as usize % (i + 1)));
        }
    }
    values
}

fn check(case: &str, requests: u32, checksum: u64, values: [u32; N]) {
    let mut expected = initial(case);
    let visits = if case == "duplicate" { 2 } else { 1 };
    let distinct = M / visits;
    for value in &mut expected[..distinct] {
        *value += visits as u32 * requests;
    }
    assert_eq!(values, expected);
    // For each destination, pass two returns consecutive pre-increment values.
    // Pass one contributes only the value before each group of visits.
    let (r, v, d) = (requests as u64, visits as u64, distinct as u64);
    let base = d * (d + 1) / 2;
    let second = r * v * base + d * (r * v) * (r * v - 1) / 2;
    let first = if case == "break" {
        0
    } else {
        v * (r * base + d * v * r * (r - 1) / 2)
    };
    assert_eq!(checksum, first + second);
}

fn run<B: Backend>(case: &str, requests: u32, timed: bool) -> (u64, u128, tx::Context<B, N, M>) {
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial(case))).unwrap();
    let mut cx = tx::Context::<B, N, M>::new();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(tx::update::K);
    let request = || {
        tx::update::bind(
            &db,
            db.values().slice(M).unwrap(),
            db.values().slice(0).unwrap(),
            M as u32,
            if case == "break" { 0 } else { M as u32 },
        )
        .unwrap()
    };
    let mut checksum = 0;
    let start = timed.then(Instant::now);
    for _ in 0..requests {
        let report = black_box(request()).run(&mut cx, policy);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        checksum += u64::from(report.result.unwrap());
    }
    let elapsed = start.map_or(0, |t| t.elapsed().as_nanos());
    check(case, requests, checksum, db.into_values());
    (checksum, elapsed, cx)
}

fn main() {
    let diagnostic = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "diag" => true,
        _ => panic!("usage: writes [diag]"),
    };
    for case in ["ascending", "descending", "shuffled", "duplicate", "break"] {
        let (requests, checksum, metrics) = if diagnostic {
            let (checksum, _, mut cx) = run::<SsStmWithCounters>(case, 1, false);
            let d = cx.scan_details().unwrap();
            let counts = cx.take_counters().unwrap();
            let cas = counts.cas_attempts.unwrap();
            assert_eq!(cas, if case == "duplicate" { 32 } else { 64 });
            assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
            let metrics = format!(
                r#""position_hits":{},"revalidate":{},"link":{},"pending":{},"loop_prepared":{},"prefetched":{},"cas_attempts":{cas},"slot":{},"rereads":{},"scanned_entries":{}"#,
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
        } else {
            run::<SsStm>(case, 256, false);
            let (checksum, elapsed, _) = run::<SsStm>(case, REQUESTS, true);
            (REQUESTS, checksum, format!(r#""elapsed_ns":{elapsed}"#))
        };
        println!(
            r#"{{"case":"{case}","m":{M},"compact":{SS_COMPACT},"ordered":{SS_ORDERED},"position":{SS_POSITION},"loop_prefetch":{SS_LOOP_PREFETCH},"requests":{requests},"checksum":{checksum},{metrics}}}"#
        );
    }
}
