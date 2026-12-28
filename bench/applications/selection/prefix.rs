//! A breakable indirect scan with a fixed bound and two reads per row.
#![forbid(unsafe_code)]

use std::{hint::black_box, time::Instant};
use stm::{Backend, Policy};
use stm_backends::{
    SS_ADAPTIVE, SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SS_REREAD, SS_SELECTIVE, SS_STATIC,
    SsStm, SsStmWithCounters,
};

const N: usize = 1024;
const M: usize = N / 2;
const POLICY: &str = env!("SS_PREFIX_POLICY");

stm::stm_module! {
    pub mod tx {
        pub transaction scan(keys: Array<512, u32>, data: Array<512, u32>, n: u32) -> u32 {
            let mut total = 0;
            for i in 0..bounded(n, 512) {
                let key = read(keys[i]);
                let value = read(data[key]);
                if value == 0 { break; }
                total = total + value;
            }
            total
        }
    }
}

fn initial(case: &str, stop: usize) -> [u32; N] {
    let mut cells = std::array::from_fn(|i| if i < M { i } else { i - M + 1 } as u32);
    match case {
        "unique" => {}
        "first" => cells[1] = 0,
        "late" => cells[385] = 384,
        "pairs" => {
            for key in &mut cells[..M] {
                *key /= 2;
            }
        }
        "break" => cells[M + stop] = 0,
        _ => unreachable!(),
    }
    cells
}

fn run<B: Backend>(
    case: &str,
    stop: usize,
    requests: u32,
    timed: bool,
) -> (u64, u128, tx::Context<B, N, 0>) {
    let cells = initial(case, stop);
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(cells)).unwrap();
    let mut cx = tx::Context::<B, N, 0>::new();
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(tx::scan::K);
    let mut checksum = 0u64;
    let start = timed.then(Instant::now);
    for _ in 0..requests {
        let request = tx::scan::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().slice(M).unwrap(),
            M as u32,
        )
        .unwrap();
        let report = black_box(request).run(&mut cx, policy);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        checksum += u64::from(report.result.unwrap());
    }
    let elapsed = start.map_or(0, |t| t.elapsed().as_nanos());
    let expected: u64 = cells[..M]
        .iter()
        .map(|&key| u64::from(cells[M + key as usize]))
        .take_while(|&value| value != 0)
        .sum();
    assert_eq!(checksum, expected * u64::from(requests));
    assert_eq!(db.into_values(), cells);
    (checksum, elapsed, cx)
}

fn report(case: &str, stop: usize, diagnostic: bool) {
    let (requests, checksum, metrics) = if diagnostic {
        let (checksum, _, mut cx) = run::<SsStmWithCounters>(case, stop, 1, false);
        let d = cx.scan_details().unwrap();
        let counters = cx.take_counters().unwrap();
        assert_eq!(counters.scanned_entries, Some(d.scanned_entries()));
        assert_eq!(counters.validations, Some(d.revalidate.calls));
        assert_eq!(counters.cas_attempts, Some(0));
        assert_eq!(d.slot.calls, 2 * (stop + 1).min(M) as u64);
        let metrics = format!(
            r#""slot_first":{},"slot_hits":{},"slot":{},"revalidate":{},"revalidate_calls":{},"loop_prepared":{},"loop_extensions":{},"predictions":{},"prefetched":{},"scanned_entries":{}"#,
            d.slot_first,
            d.slot_hits,
            d.slot.entries,
            d.revalidate.entries,
            d.revalidate.calls,
            d.loop_prepared,
            d.loop_extensions,
            d.predictions,
            d.prefetched,
            d.scanned_entries()
        );
        (1, checksum, metrics)
    } else {
        let requests = if stop == M {
            64
        } else {
            50_000 / (stop as u32 + 1)
        };
        run::<SsStm>(case, stop, 4, false);
        let (checksum, elapsed, _) = run::<SsStm>(case, stop, requests, true);
        (requests, checksum, format!(r#""elapsed_ns":{elapsed}"#))
    };
    println!(
        r#"{{"case":"{case}","n":{M},"stop":{stop},"policy":"{POLICY}","ordered":{SS_ORDERED},"position":{SS_POSITION},"static":{SS_STATIC},"adaptive":{SS_ADAPTIVE},"loop_prefetch":{SS_LOOP_PREFETCH},"reread":{SS_REREAD},"selective":{SS_SELECTIVE},"requests":{requests},"checksum":{checksum},{metrics}}}"#
    );
}

fn main() {
    let diagnostic = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "diag" => true,
        _ => panic!("usage: prefix [diag]"),
    };
    for case in ["unique", "first", "late", "pairs"] {
        report(case, M, diagnostic);
    }
    for stop in [0, 1, 4, 8, 16, 32, 64] {
        report("break", stop, diagnostic);
    }
}
