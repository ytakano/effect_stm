//! Single-worker probe. Use "diag" for counters without timing.
#![forbid(unsafe_code)]
use std::{hint::black_box, time::Instant};
use stm::{Backend, Policy};
use stm_backends::{
    SS_ADAPTIVE, SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SS_REREAD, SS_SELECTIVE, SS_STATIC,
    SsStm, SsStmWithCounters,
};

const M: usize = 64;
const N: usize = 3 * M;
const UPDATES: u32 = 3000;

stm::stm_module! {
    pub mod tx {
        pub transaction update(keys: Array<64, u32>, data: Array<64, u32>, n: u32) -> u32 {
            let mut first = 0;
            for i in 0..bounded(n, 64) {
                let key = read(keys[i]);
                first = first + read(data[key]);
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

        pub transaction scan(data: Array<64, u32>, n: u32, stop: u32) -> u32 {
            let mut total = 0;
            for i in 0..bounded(n, 64) {
                let value = read(data[i]);
                if i == stop { break; }
                total = total + value;
            }
            total
        }
    }
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    n: u32,
    stop: u32,
}

impl Case {
    fn scan(self) -> bool {
        self.name.starts_with("scan")
    }

    fn offset(self, request: u32) -> usize {
        if self.name == "alternating" && request % 2 == 1 {
            2 * M
        } else {
            M
        }
    }

    fn initial(self) -> [u32; N] {
        let mut values = [0; N];
        for i in 0..M {
            values[i] = (i + 1) as u32;
            // Every destination in the duplicate sequence occurs 32 rows apart.
            values[M * 2 + i] = (i % 32) as u32;
            values[M + i] = match self.name {
                "descending" => M - i - 1,
                "duplicate" => i % 32,
                "sparse" if i == 7 || i == 39 => i - 7,
                _ => i,
            } as u32;
        }
        if self.name == "shuffled" {
            let mut state = 12345u32;
            for i in (1..M).rev() {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                values.swap(M + i, M + (state >> 16) as usize % (i + 1));
            }
        }
        values
    }

    fn check(self, requests: u32, checksum: u64, final_cells: &[u32; N]) {
        let mut values = self.initial();
        let mut sum = 0u64;
        if self.scan() {
            let len = self.n.min(self.stop) as usize;
            sum = u64::from(requests) * values[..len].iter().copied().map(u64::from).sum::<u64>();
        } else {
            for r in 0..requests {
                let offset = self.offset(r);
                for update in [false, true] {
                    for i in 0..M {
                        let k = values[offset + i] as usize;
                        sum += u64::from(values[k]);
                        values[k] += u32::from(update);
                    }
                }
            }
        }
        assert_eq!(sum, checksum);
        assert_eq!(&values, final_cells);
    }
}

fn run<B: Backend>(
    case: Case,
    requests: u32,
    timed: bool,
) -> (u64, [u32; N], u128, tx::Context<B, { 2 * M }, M>) {
    let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(case.initial())).unwrap();
    let mut cx = tx::Context::<B, { 2 * M }, M>::new();
    let budget = if case.scan() {
        tx::scan::K
    } else {
        tx::update::K
    };
    let policy = Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(budget);
    let mut checksum = 0u64;
    let start = timed.then(Instant::now);
    for r in 0..requests {
        let data = db.values().slice(0).unwrap();
        let report = if case.scan() {
            black_box(tx::scan::bind(&db, data, case.n, case.stop).unwrap()).run(&mut cx, policy)
        } else {
            let keys = db.values().slice(case.offset(r)).unwrap();
            black_box(tx::update::bind(&db, keys, data, case.n).unwrap()).run(&mut cx, policy)
        };
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        checksum += u64::from(report.result.unwrap());
    }
    let elapsed = start.map_or(0, |t| t.elapsed().as_nanos());
    let values = db.into_values();
    case.check(requests, checksum, &values);
    (checksum, values, elapsed, cx)
}

fn report(case: Case, diagnostic: bool) {
    let Case { name, n, stop } = case;
    let (requests, checksum, values, metrics) = if diagnostic {
        let requests = if name == "alternating" { 4 } else { 1 };
        let (checksum, values, _, mut cx) = run::<SsStmWithCounters>(case, requests, false);
        let d = cx.scan_details().unwrap();
        let counts = cx.take_counters().unwrap();
        assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
        assert_eq!(
            counts.validations,
            Some(d.revalidate.calls + d.finalize.calls)
        );
        let metrics = format!(
            r#""slot_first":{},"slot_hits":{},"slot":{},"position_hits":{},"rereads":{},"pending":{},"link":{},"revalidate":{},"revalidate_calls":{},"finalize":{},"loop_prepared":{},"loop_extensions":{},"prefetched":{},"cas_attempts":{},"scanned_entries":{}"#,
            d.slot_first,
            d.slot_hits,
            d.slot.entries,
            d.position_hits,
            d.rereads,
            d.pending.entries,
            d.link.entries,
            d.revalidate.entries,
            d.revalidate.calls,
            d.finalize.entries,
            d.loop_prepared,
            d.loop_extensions,
            d.prefetched,
            counts.cas_attempts.unwrap(),
            d.scanned_entries()
        );
        (requests, checksum, values, metrics)
    } else {
        let requests = if case.scan() {
            100_000 / n.min(stop + 1)
        } else {
            UPDATES
        };
        run::<SsStm>(case, 256, false);
        let (checksum, values, elapsed, _) = run::<SsStm>(case, requests, true);
        (
            requests,
            checksum,
            values,
            format!(r#""elapsed_ns":{elapsed}"#),
        )
    };
    println!(
        r#"{{"case":"{name}","n":{n},"stop":{stop},"ordered":{SS_ORDERED},"position":{SS_POSITION},"static":{SS_STATIC},"adaptive":{SS_ADAPTIVE},"loop_prefetch":{SS_LOOP_PREFETCH},"reread":{SS_REREAD},"selective":{SS_SELECTIVE},"requests":{requests},"checksum":{checksum},"cells":{values:?},{metrics}}}"#
    );
}

fn main() {
    let diagnostic = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "diag" => true,
        _ => panic!("usage: patterns [diag]"),
    };
    for name in [
        "ascending",
        "descending",
        "shuffled",
        "duplicate",
        "sparse",
        "alternating",
    ] {
        report(
            Case {
                name,
                n: 64,
                stop: 64,
            },
            diagnostic,
        );
    }
    for n in [1, 8, 15, 16, 17, 64] {
        report(
            Case {
                name: "scan",
                n,
                stop: 64,
            },
            diagnostic,
        );
    }
    for stop in [0, 1, 16] {
        report(
            Case {
                name: "scan-break",
                n: 64,
                stop,
            },
            diagnostic,
        );
    }
}
