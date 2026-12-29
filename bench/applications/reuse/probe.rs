//! Fixed-store single-worker probe with a sequential oracle outside the timer.
#![forbid(unsafe_code)]

use std::{hint::black_box, time::Instant};
use stm::{Backend, Policy};
use stm_backends::{SS_ORDERED, SS_REREAD, SS_REUSE_MIN, SS_REUSE_MODE, SsStm, SsStmWithCounters};

const M: usize = 64;
const N: usize = 2 * M;

stm::stm_module! {
    pub mod tx {
        pub transaction chase(next: Array<64, u32>, n: u32) -> u32 {
            let mut idx = 0;
            for i in 0..bounded(n, 64) {
                idx = read(next[idx]);
            }
            idx + 1
        }

        pub transaction pending(next: Array<64, u32>, out: Array<64, u32>, n: u32) -> u32 {
            let mut idx = 0;
            for i in 0..bounded(n, 64) {
                let value = read(next[idx]);
                write(out[i], value + 1);
                idx = read(out[i]) - 1;
            }
            idx + 1
        }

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
    }
}

#[derive(Clone, Copy)]
struct Case {
    kind: &'static str,
    n: usize,
    period: usize,
}

impl Case {
    fn update(self) -> bool {
        matches!(self.kind, "ascending" | "duplicate")
    }

    fn initial(self) -> [u32; N] {
        let mut cells = [0; N];
        for i in 0..M {
            if self.update() {
                cells[i] = (i + 1) as u32;
                cells[M + i] = (i % self.period) as u32;
            } else {
                cells[i] = ((i + 1) % self.period) as u32;
            }
        }
        cells
    }

    fn expected(self, cells: &mut [u32; N]) -> u32 {
        let mut sum = 0;
        if self.update() {
            for pass in 0..2 {
                for i in 0..self.n {
                    let k = i % self.period;
                    sum += cells[k];
                    cells[k] += pass;
                }
            }
        } else {
            if self.kind == "pending" {
                for i in 0..self.n {
                    cells[M + i] = ((i + 1) % self.period) as u32 + 1;
                }
            }
            sum = (self.n % self.period) as u32 + 1;
        }
        sum
    }

    fn run<B: Backend, const R: usize>(
        self,
        requests: usize,
        timed: bool,
    ) -> (u64, u128, tx::Context<B, R, M>) {
        let mut expected = self.initial();
        let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(expected)).unwrap();
        let mut cx = tx::Context::<B, R, M>::new();
        let n = self.n as u32;
        let policy = Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(tx::chase::K.max(tx::pending::K).max(tx::update::K));
        let mut reports = Vec::new();
        reports.resize_with(requests, || None);
        let start = timed.then(Instant::now);
        for report in &mut reports {
            let data = db.values().slice(0).unwrap();
            let other = db.values().slice(M).unwrap();
            *report = Some(if self.update() {
                black_box(tx::update::bind(&db, other, data, n).unwrap()).run(&mut cx, policy)
            } else if self.kind == "pending" {
                black_box(tx::pending::bind(&db, data, other, n).unwrap()).run(&mut cx, policy)
            } else {
                black_box(tx::chase::bind(&db, data, n).unwrap()).run(&mut cx, policy)
            });
        }
        let elapsed = start.map_or(0, |t| t.elapsed().as_nanos());
        let mut checksum = 0;
        for report in reports {
            let report = report.unwrap();
            assert_eq!((report.attempts, report.conflicts), (1, 0));
            let value = report.result.unwrap();
            assert_eq!(value, self.expected(&mut expected));
            checksum += u64::from(value);
        }
        assert_eq!(db.into_values(), expected);
        (checksum, elapsed, cx)
    }
}

fn measure<const R: usize>(diag: bool, kind: &'static str, n: usize, period: usize, count: usize) {
    let case = Case { kind, n, period };
    let requests = if diag { 1 } else { count };
    let (checksum, metrics) = if diag {
        let (sum, _, mut cx) = case.run::<SsStmWithCounters, R>(requests, false);
        let d = cx.scan_details().unwrap();
        let stats = cx.take_counters().unwrap();
        assert_eq!(stats.scanned_entries, Some(d.scanned_entries()));
        assert_eq!(
            stats.validations,
            Some(d.revalidate.calls + d.finalize.calls)
        );
        let fields = format!(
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
            stats.cas_attempts.unwrap(),
            d.scanned_entries()
        );
        (sum, fields)
    } else {
        case.run::<SsStm, R>(128, false);
        let (sum, elapsed, _) = case.run::<SsStm, R>(requests, true);
        (sum, format!(r#""elapsed_ns":{elapsed}"#))
    };
    println!(
        r#"{{"case":"{kind}-{n}","n":{n},"period":{period},"read_cap":{R},"ordered":{SS_ORDERED},"reread":{SS_REREAD},"reuse_mode":"{SS_REUSE_MODE}","reuse_min":{SS_REUSE_MIN},"requests":{requests},"checksum":{checksum},{metrics}}}"#
    );
}

fn main() -> Result<(), &'static str> {
    let diag = match std::env::args().nth(1).as_deref() {
        Some("diag") => true,
        Some("time") => false,
        _ => return Err("expected time or diag"),
    };
    for kind in ["unique", "cycle"] {
        let divisor = if kind == "unique" { 1 } else { 2 };
        measure::<8>(diag, kind, 8, 8 / divisor, 60_000);
        measure::<15>(diag, kind, 15, 15 / divisor, 30_000);
        measure::<16>(diag, kind, 16, 16 / divisor, 30_000);
        measure::<64>(diag, kind, 64, 64 / divisor, 3_000);
    }
    measure::<64>(diag, "wide-unique", 8, 8, 60_000);
    measure::<64>(diag, "wide-cycle", 8, 4, 60_000);
    measure::<16>(diag, "tail", 16, 15, 30_000);
    measure::<17>(diag, "tail", 17, 16, 30_000);
    measure::<64>(diag, "tail", 64, 63, 3_000);
    measure::<64>(diag, "few", 64, 4, 9_000);
    measure::<64>(diag, "exact", 64, 16, 6_000);
    measure::<64>(diag, "pending", 64, 32, 1_500);
    measure::<128>(diag, "ascending", 64, 64, 600);
    measure::<128>(diag, "duplicate", 64, 32, 600);
    Ok(())
}
