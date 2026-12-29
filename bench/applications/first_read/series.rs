//! Straight-line fixed-store reads and the original dependent controls.
#![forbid(unsafe_code)]

mod dependent;

use std::{hint::black_box, time::Instant};
use stm::{Backend, Policy, Report};
use stm_backends::{TrialSs, TrialSsWithCounters};

const N: usize = 16;
const W: usize = 8;
const WARMUP: u32 = 1_024;

stm::stm_module! {
    pub mod tx {
        pub transaction sum2(a: Array<16, u32>, mask: u32) -> u32 {
            read(a[0 & mask]) + read(a[1 & mask])
        }

        pub transaction sum4(a: Array<16, u32>, mask: u32) -> u32 {
            read(a[0 & mask]) + read(a[1 & mask])
                + read(a[2 & mask]) + read(a[3 & mask])
        }

        pub transaction sum8(a: Array<16, u32>, mask: u32) -> u32 {
            read(a[0 & mask]) + read(a[1 & mask])
                + read(a[2 & mask]) + read(a[3 & mask])
                + read(a[4 & mask]) + read(a[5 & mask])
                + read(a[6 & mask]) + read(a[7 & mask])
        }

        pub transaction sum16(a: Array<16, u32>, mask: u32) -> u32 {
            read(a[0 & mask]) + read(a[1 & mask])
                + read(a[2 & mask]) + read(a[3 & mask])
                + read(a[4 & mask]) + read(a[5 & mask])
                + read(a[6 & mask]) + read(a[7 & mask])
                + read(a[8 & mask]) + read(a[9 & mask])
                + read(a[10 & mask]) + read(a[11 & mask])
                + read(a[12 & mask]) + read(a[13 & mask])
                + read(a[14 & mask]) + read(a[15 & mask])
        }
    }
}

#[derive(Default)]
struct Totals {
    successes: u32,
    attempts: u64,
    conflicts: u64,
    checksum: u64,
}

fn roll(checksum: u64, value: u32) -> u64 {
    checksum
        .wrapping_mul(1_099_511_628_211)
        .wrapping_add(value.into())
}

// Use the same loop for warmup and timing. Keep the input opaque on every call.
#[inline(never)]
fn batch(requests: u32, mask: u32, run: &mut impl FnMut(u32) -> Report<u32>) -> Totals {
    let mut totals = Totals::default();
    for _ in 0..requests {
        let report = run(black_box(mask));
        totals.attempts += u64::from(report.attempts);
        totals.conflicts += u64::from(report.conflicts);
        if let Ok(value) = report.result {
            totals.successes += 1;
            totals.checksum = roll(totals.checksum, value);
        }
    }
    black_box(totals)
}

impl Totals {
    fn check(&self, requests: u32, n: u32, mask: u32) {
        // Each complete cycle returns 1 + 2 + ... + (mask + 1).
        let value = n * (mask + 2) / 2;
        let expected = (0..requests).fold(0, |sum, _| roll(sum, value));
        assert_eq!(self.successes, requests);
        assert_eq!(self.attempts, u64::from(requests));
        assert_eq!(self.conflicts, 0);
        assert_eq!(self.checksum, expected);
    }
}

fn diagnostics<B: Backend, const R: usize>(
    cx: &mut tx::Context<B, R, W>,
    n: u32,
    mask: u32,
    reuse: bool,
) -> String {
    let d = cx.scan_details().unwrap();
    let cas_attempts = cx.take_counters().unwrap().cas_attempts.unwrap();
    let distinct = u64::from(mask + 1);
    let hits = u64::from(n) - distinct;
    let rereads = if reuse { hits } else { 0 };
    // First reads grow the log by one. All later hits see the full prefix.
    let entries = distinct * (distinct - 1) / 2 + distinct * (hits - rereads);
    assert_eq!(d.slot_first, distinct);
    assert_eq!(d.slot_hits, hits);
    assert_eq!(d.rereads, rereads);
    assert_eq!(d.revalidate.entries, entries);
    assert_eq!(d.link.entries, 0);
    assert_eq!(cas_attempts, 0);
    assert_eq!(d.prefetched, 0);
    format!(
        r#""slot_first":{},"slot_hits":{},"rereads":{},"revalidate_entries":{},"link_entries":{},"cas_attempts":{cas_attempts},"prefetched":{}"#,
        d.slot_first, d.slot_hits, d.rereads, d.revalidate.entries, d.link.entries, d.prefetched
    )
}

fn measure<B: Backend, const R: usize>(
    trial: &str,
    diag: bool,
    reuse: bool,
    n: u32,
    count: u32,
    request: impl Fn(&tx::Stm<B, N>, &mut tx::Context<B, R, W>, u32) -> Report<u32>,
) {
    let masks = [n - 1, 0, 3];
    let masks = if n == 8 { &masks[..] } else { &masks[..2] };
    let requests = if diag { 1 } else { count };
    let mode = if diag { "diag" } else { "time" };
    for &mask in masks {
        let initial: [u32; N] = std::array::from_fn(|i| i as u32 + 1);
        let db = tx::Stm::<B>::with_layout(tx::Layout::fixed(initial)).unwrap();
        let mut cx = tx::Context::<B, R, W>::new();
        let mut run = |mask| request(&db, &mut cx, mask);
        let (totals, metrics) = if diag {
            let totals = batch(requests, mask, &mut run);
            (totals, diagnostics(&mut cx, n, mask, reuse))
        } else {
            batch(WARMUP, mask, &mut run).check(WARMUP, n, mask);
            let start = Instant::now();
            let totals = batch(requests, mask, &mut run);
            let elapsed_ns = start.elapsed().as_nanos();
            assert!(elapsed_ns > 0);
            (totals, format!(r#""elapsed_ns":{elapsed_ns}"#))
        };
        totals.check(requests, n, mask);
        let final_values = db.into_values();
        assert_eq!(final_values, initial);
        println!(
            r#"{{"mode":"{mode}","trial":"{trial}","n":{n},"mask":{mask},"read_cap":{R},"write_cap":{W},"requests":{requests},"successes":{},"attempts":{},"conflicts":{},"checksum":{},"final_values":{final_values:?},{metrics}}}"#,
            totals.successes, totals.attempts, totals.conflicts, totals.checksum
        );
    }
}

fn series<B: Backend>(trial: &str, diag: bool, reuse: bool) {
    macro_rules! probe {
        ($tx:ident, $n:literal, $r:literal, $count:literal) => {{
            let policy = Policy::max_attempts(1)
                .unwrap()
                .with_instruction_budget(tx::$tx::K);
            measure::<B, $r>(trial, diag, reuse, $n, $count, |db, cx, mask| {
                tx::$tx::bind(db, db.values().array(), mask)
                    .unwrap()
                    .run(cx, policy)
            });
        }};
    }
    probe!(sum2, 2, 16, 200_000);
    probe!(sum4, 4, 16, 150_000);
    probe!(sum8, 8, 16, 80_000);
    probe!(sum16, 16, 16, 40_000);
    probe!(sum8, 8, 64, 80_000);
    dependent::run::<B>(trial, diag);
}

fn main() -> Result<(), &'static str> {
    if stm_backends::SS_REREAD
        || stm_backends::SS_SELECTIVE
        || stm_backends::SS_LOOP_PREFETCH
        || stm_backends::SS_REUSE_MODE != "off"
        || stm_backends::SS_INDEX != "none"
    {
        return Err("series requires ss-ordered without other SS experiments");
    }
    let mut args = std::env::args().skip(1);
    let diag = match args.next().as_deref() {
        Some("time") => false,
        Some("diag") => true,
        _ => return Err("expected time or diag"),
    };
    let trial = args.next().ok_or("missing trial")?;
    if args.next().is_some() {
        return Err("unexpected extra arguments");
    }
    macro_rules! dispatch {
        ($reuse:literal, $($flag:literal),+) => {
            if diag {
                series::<TrialSsWithCounters<$reuse, $($flag),+>>(&trial, true, $reuse)
            } else {
                series::<TrialSs<$reuse, $($flag),+>>(&trial, false, $reuse)
            }
        };
    }
    match trial.as_str() {
        "ordered" => dispatch!(false, false),
        "matched" => dispatch!(true, false),
        "single" => dispatch!(true, true),
        "leading" => dispatch!(true, true, true),
        "split" => dispatch!(true, true, false, true),
        "wide" => dispatch!(true, true, true, true),
        _ => return Err("expected ordered, matched, single, leading, split or wide"),
    }
    Ok(())
}
