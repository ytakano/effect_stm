//! Single-worker controls for generated loops. Count one request separately
//! from the normal backend's timed requests, reusing its context throughout.
use super::control;
use serde::Serialize;
use serde_json::json;
use std::{hint::black_box, time::Instant};
use stm::{Backend, Policy, Report, spi::ScanDetails};
use stm_backends::{
    SS_INDEX, SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SS_REREAD, SS_SELECTIVE, SsStm,
    SsStmWithCounters,
};

const N: usize = 1024;
const HALF: usize = N / 2;

stm::stm_module! {
    pub mod tx {
        pub transaction single(data: Array<1024, u32>, n: u32) -> u32 {
            let mut total = 0;
            for i in 0..bounded(n, 1024) {
                total = total + read(data[i]);
            }
            total
        }

        pub transaction twice(data: Array<1024, u32>, n: u32) -> u32 {
            let mut first = 0;
            for i in 0..bounded(n, 1024) {
                first = first + read(data[i]);
            }
            let mut total = first;
            for i in 0..bounded(n, 1024) {
                total = total + read(data[i]);
            }
            total
        }

        pub transaction gather(keys: Array<512, u32>, data: Array<512, u32>, n: u32) -> u32 {
            let mut first = 0;
            for i in 0..bounded(n, 512) {
                let key = read(keys[i]);
                first = first + read(data[key]);
            }
            let mut total = first;
            for i in 0..bounded(n, 512) {
                let key = read(keys[i]);
                total = total + read(data[key]);
            }
            total
        }

        pub transaction early(keys: Array<512, u32>, data: Array<512, u32>, n: u32) -> u32 {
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

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Pattern {
    Single,
    Twice,
    Gather,
    Duplicate,
    Early,
}

use Pattern::*;

fn cases() -> impl Iterator<Item = (Pattern, usize)> {
    [Single, Twice, Gather, Duplicate, Early]
        .into_iter()
        .flat_map(|pattern| [8, 64, 256, 1024].map(|words| (pattern, words)))
}

impl Pattern {
    fn initial(self) -> [u32; N] {
        std::array::from_fn(|i| match self {
            Single | Twice => i as u32 + 1,
            Duplicate if i < HALF => (i / 2) as u32,
            _ if i < HALF => i as u32,
            Early if i == HALF => 0,
            _ => (i - HALF) as u32 + 1,
        })
    }

    // Independent closed forms for the sum, distinct slots and total reads.
    fn expected(self, words: usize) -> (u32, u64, u64) {
        let w = words as u32;
        let n = w / 2;
        let m = n / 2;
        let (value, distinct, reads) = match self {
            Single => (w * (w + 1) / 2, w, w),
            Twice => (w * (w + 1), w, 2 * w),
            Gather => (n * (n + 1), 2 * n, 4 * n),
            Duplicate => (2 * m * (m + 1), n + m, 4 * n),
            Early => (0, 2, 2),
        };
        (value, distinct.into(), reads.into())
    }

    #[inline(never)]
    fn request<B: Backend>(
        self,
        db: &tx::Stm<B, N>,
        cx: &mut tx::Context<B, N, 0>,
        words: usize,
    ) -> Report<u32> {
        let policy = Policy::max_attempts(8).unwrap();
        let w = words as u32;
        match self {
            Single => tx::single::bind(db, db.values().slice(0).unwrap(), w)
                .unwrap()
                .run(cx, policy.with_instruction_budget(tx::single::K)),
            Twice => tx::twice::bind(db, db.values().slice(0).unwrap(), w)
                .unwrap()
                .run(cx, policy.with_instruction_budget(tx::twice::K)),
            Gather | Duplicate => tx::gather::bind(
                db,
                db.values().slice(0).unwrap(),
                db.values().slice(HALF).unwrap(),
                w / 2,
            )
            .unwrap()
            .run(cx, policy.with_instruction_budget(tx::gather::K)),
            Early => tx::early::bind(
                db,
                db.values().slice(0).unwrap(),
                db.values().slice(HALF).unwrap(),
                w / 2,
            )
            .unwrap()
            .run(cx, policy.with_instruction_budget(tx::early::K)),
        }
    }

    fn diagnose(self, words: usize) -> (u32, ScanDetails) {
        let initial = self.initial();
        let db = tx::Stm::<SsStmWithCounters>::with_layout(tx::Layout::fixed(initial)).unwrap();
        let mut cx = tx::Context::new();
        let (value, distinct, reads) = self.expected(words);
        let report = self.request(&db, &mut cx, words);
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (Ok(value), 1, 0)
        );
        let d = cx.scan_details().unwrap();
        let counters = cx.take_counters().unwrap();
        assert_eq!(d.slot.calls, reads);
        assert_eq!(d.slot_first, distinct);
        assert_eq!(d.slot_hits, reads - distinct);
        assert_eq!(counters.scanned_entries, Some(d.scanned_entries()));
        assert_eq!(counters.validations, Some(d.revalidate.calls));
        assert_eq!(counters.cas_attempts, Some(0));
        assert_eq!(db.into_values(), initial);
        (value, d)
    }
}

pub fn run() {
    for (pattern, words) in cases() {
        let (value, d) = pattern.diagnose(words);
        let initial = pattern.initial();
        let db = tx::Stm::<SsStm>::with_layout(tx::Layout::fixed(initial)).unwrap();
        let mut cx = tx::Context::new();
        let reps = match pattern {
            Early => 10_000,
            _ => (8_000_000 / (words * words)).clamp(16, 100_000),
        };
        let request = |cx: &mut _| pattern.request(&db, cx, black_box(words));
        assert_eq!(request(&mut cx).result, Ok(value));
        let mut sum = 0_u64;
        let start = Instant::now();
        for _ in 0..reps {
            sum += u64::from(black_box(request(&mut cx).result.unwrap()));
        }
        let elapsed = start.elapsed().as_nanos();
        assert_eq!(sum, u64::from(value) * reps as u64);
        assert_eq!(db.into_values(), initial);
        println!(
            "{}",
            json!({
                "reread": SS_REREAD, "index": SS_INDEX, "selective": SS_SELECTIVE,
                "position": SS_POSITION, "prefetch": SS_LOOP_PREFETCH, "ordered": SS_ORDERED,
                "pattern": pattern, "words": words, "reps": reps, "elapsed_ns": elapsed, "value": value,
                "slot_first": d.slot_first, "slot_hits": d.slot_hits, "slot_entries": d.slot.entries,
                "position_hits": d.position_hits, "rereads": d.rereads, "loop_prepared": d.loop_prepared,
                "loop_extensions": d.loop_extensions, "predictions": d.predictions, "prefetched": d.prefetched,
                "revalidate_entries": d.revalidate.entries, "revalidate_calls": d.revalidate.calls,
            })
        );
    }
}

// Keep the generated request and its context in the measured stack interval.
#[inline(never)]
fn probe(pattern: Pattern, db: &tx::Stm<SsStm, N>, expected: u32) -> u32 {
    let mut cx = tx::Context::new();
    let report = pattern.request(db, &mut cx, black_box(N));
    let value = report.result.unwrap();
    assert_eq!((value, report.attempts, report.conflicts), (expected, 1, 0));
    black_box(&cx);
    black_box(value)
}

pub fn resources() {
    for pattern in [Single, Twice, Gather, Early] {
        let mut initial = pattern.initial();
        let expected = if matches!(pattern, Early) {
            // Reach every batch boundary before breaking on the final value.
            initial[HALF] = 1;
            initial[N - 1] = 0;
            ((HALF - 1) * HALF / 2) as u32
        } else {
            pattern.expected(N).0
        };
        let db = tx::Stm::<SsStm>::with_layout(tx::Layout::fixed(initial)).unwrap();
        control::marker();
        let value = probe(pattern, &db, expected);
        control::marker();
        assert_eq!(db.into_values(), initial);
        println!(
            "{}",
            json!({
                "reread": SS_REREAD, "index": SS_INDEX, "selective": SS_SELECTIVE,
                "position": SS_POSITION, "prefetch": SS_LOOP_PREFETCH, "ordered": SS_ORDERED,
                "pattern": pattern, "capacity": N, "writes": 0,
                "store_bytes": size_of::<tx::Stm<SsStm, N>>(),
                "scratch_bytes": size_of::<tx::Context<SsStm, N, 0>>(),
                "lane_bytes": size_of::<stm::spi::LoopRead>(), "value": value,
            })
        );
    }
}

#[test]
fn generated_loops_match_closed_forms_and_use_only_executed_reads() {
    assert_eq!(cases().count(), 20);
    for (pattern, words) in cases() {
        let (value, d) = pattern.diagnose(words);
        let w = words as u64;
        let (positions, prepared, predictions, consumed) = match pattern {
            Single => (0, w, 0, w),
            Twice => (w, w, 0, w),
            Gather => (w, w, w / 2, w),
            // The first repeated data slot shifts every later position.
            Duplicate => (3, w, w / 2, w),
            Early => (0, w.min(16), w.min(16) / 2, 2),
        };
        assert_eq!(d.position_hits, if SS_POSITION { positions } else { 0 });
        assert_eq!(d.loop_prepared, if SS_LOOP_PREFETCH { prepared } else { 0 });
        // Only Early has a break, and it never reaches a second batch.
        assert_eq!(d.loop_extensions, 0);
        assert_eq!(
            d.predictions,
            if SS_LOOP_PREFETCH { predictions } else { 0 }
        );
        assert_eq!(d.prefetched, if SS_LOOP_PREFETCH { consumed } else { 0 });
        let second = match pattern {
            Twice | Gather | Duplicate => w,
            Single | Early => 0,
        };
        let reused = if SS_REREAD || SS_SELECTIVE {
            second
        } else {
            d.position_hits
        };
        // A repeated key on the first pass is not statically known. The
        // all-read variant can still reuse it when no prefetch is present.
        let duplicates = d.slot_hits - second;
        let first_reused = if SS_REREAD && !SS_LOOP_PREFETCH {
            duplicates
        } else {
            0
        };
        assert_eq!(d.rereads, first_reused + reused);
        assert_eq!(d.revalidate.calls + d.rereads + d.prefetched, d.slot.calls);
        let first_entries = if SS_LOOP_PREFETCH {
            0
        } else {
            // Each duplicate data read follows three new slots per pair.
            let repeated = duplicates - first_reused;
            d.slot_first * (d.slot_first - 1) / 2 + 3 * repeated * (repeated + 1) / 2
        };
        assert_eq!(
            d.revalidate.entries,
            first_entries + (second - reused) * d.slot_first
        );

        let initial = pattern.initial();
        let db = tx::Stm::<SsStm>::with_layout(tx::Layout::fixed(initial)).unwrap();
        let report = pattern.request(&db, &mut tx::Context::new(), words);
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (Ok(value), 1, 0)
        );
        assert_eq!(db.into_values(), initial);
    }
}
