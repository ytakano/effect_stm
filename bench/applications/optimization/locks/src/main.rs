//! Single-worker SPI diagnostic. Times include the observer and clock overhead.
//! The adjacent clock reads are a control only. Do not subtract their duration.
#![forbid(unsafe_code)]

use std::cell::Cell;
use std::time::Instant;

use stm_backends::model::{FixedFixture, Observer, Step};
use stm_backends::{
    GroupedSsStmFor, GroupedSsStmWithCountersFor, SS_INDEX, SS_REREAD, SsStm, SsStmWithCounters,
    ss_use_index,
};
use stm_spi::{Attempt, Backend, VersionFamily, VersionGroups};

struct Four;
impl VersionGroups for Four {
    const FAMILIES: &'static [VersionFamily] = &[VersionFamily {
        rows: usize::MAX,
        columns: &[(0, 4), (1, 4), (2, 4), (3, 4)],
    }];
}

#[derive(Clone, Copy, Default)]
struct Trace {
    acquired: usize,
    released: usize,
    writes: usize,
    start: Option<Instant>,
    end: Option<Instant>,
}

thread_local! {
    static TRACE: Cell<Trace> = Cell::new(Trace::default());
}

struct Probe<const TIMED: bool>;
type Checked<B> = <B as FixedFixture>::Instrumented<Probe<false>>;
type Timed<B> = <B as FixedFixture>::Instrumented<Probe<true>>;

impl<const TIMED: bool> Observer for Probe<TIMED> {
    #[inline]
    fn step(step: Step) {
        // SS acquires all locks before publishing and then releases them all.
        // Ignore reads before touching TLS. Check observations after commit.
        if !matches!(step, Step::Cas64(Ok(_)) | Step::Store64(_))
            && (TIMED || !matches!(step, Step::Store(_)))
        {
            return;
        }
        let _ = TRACE.try_with(|cell| {
            let mut trace = cell.get();
            match step {
                Step::Cas64(Ok(_)) => {
                    if TIMED && trace.acquired == 0 {
                        trace.start = Some(Instant::now());
                    }
                    trace.acquired = trace.acquired.saturating_add(1);
                }
                Step::Store64(_) => {
                    trace.released = trace.released.saturating_add(1);
                    if TIMED && trace.released == trace.acquired {
                        trace.end = Some(Instant::now());
                    }
                }
                _ => trace.writes = trace.writes.saturating_add(1),
            }
            cell.set(trace);
        });
    }
}

fn expected(slot: usize, writes: usize, round: u32) -> u32 {
    slot as u32 + if slot < writes { round } else { 0 }
}

fn attempt<B: Backend, const R: usize, const W: usize>(
    store: &B::Store<R>,
    scratch: &mut B::Scratch<R, W>,
    round: u32,
) -> Trace {
    let mut tx = B::begin(store, scratch).unwrap();
    for _ in 0..2 {
        for slot in 0..R {
            assert_eq!(tx.read(slot), Ok(expected(slot, W, round)));
        }
    }
    for slot in 0..W {
        tx.write(slot, slot as u32 + round + 1).unwrap();
    }
    tx.commit().unwrap();
    TRACE.take()
}

// Odd sample count, nearest-rank p99. Keep all observations after warmup.
fn summary(values: &mut [u128]) -> (u128, u128) {
    values.sort_unstable();
    let rank = (99 * values.len()).div_ceil(100);
    (values[values.len() / 2], values[rank - 1])
}

fn run<C: FixedFixture, B: FixedFixture, const R: usize, const W: usize>(
    width: usize,
    samples: u32,
) {
    let locks = W.div_ceil(width);
    let groups = R.div_ceil(width);
    let passes = if width == 1 && !SS_REREAD {
        2 * R
    } else {
        groups
    };
    let initial: [u32; R] = std::array::from_fn(|i| i as u32);
    let checked = Checked::<C>::init(initial);
    let mut counts = Checked::<C>::scratch::<R, W>();
    let trace = attempt::<Checked<C>, R, W>(&checked, &mut counts, 0);
    let details = Checked::<C>::scan_details(&counts).unwrap();
    let total = Checked::<C>::take_counters(&mut counts).unwrap();
    assert_eq!(trace.acquired, locks);
    assert_eq!(trace.released, locks);
    assert_eq!(trace.writes, W);
    let committed: [u32; R] = std::array::from_fn(|slot| expected(slot, W, 1));
    assert_eq!(Checked::<C>::into_values(checked), committed);
    assert_eq!(total.cas_attempts, Some(locks as u64));
    assert_eq!(total.validations, Some((passes + 1) as u64));
    assert_eq!(details.revalidate.calls, passes as u64);
    assert_eq!(details.finalize.calls, 1);
    assert_eq!(details.finalize.entries, groups as u64);
    assert_eq!(total.scanned_entries, Some(details.scanned_entries()));

    let store = Timed::<B>::init(initial);
    let mut scratch = Timed::<B>::scratch::<R, W>();
    let mut hold = Vec::with_capacity(samples as usize);
    let mut clock = Vec::with_capacity(samples as usize);
    for round in 0..=samples {
        let before = Instant::now();
        let after = Instant::now();
        let trace = attempt::<Timed<B>, R, W>(&store, &mut scratch, round);
        assert_eq!(trace.acquired, locks);
        assert_eq!(trace.released, locks);
        let start = trace.start.unwrap();
        let elapsed = trace.end.unwrap().checked_duration_since(start).unwrap();
        if round != 0 {
            hold.push(elapsed.as_nanos());
            clock.push(after.checked_duration_since(before).unwrap().as_nanos());
        }
    }
    let values = Timed::<B>::into_values(store);
    for (i, value) in values.into_iter().enumerate() {
        assert_eq!(value, expected(i, W, samples + 1));
    }

    let (median, p99) = summary(&mut hold);
    let (control, control_p99) = summary(&mut clock);
    let indexed = width == 4 && ss_use_index(R, W);
    let validations = total.validations.unwrap();
    println!(
        "{SS_REREAD},{SS_INDEX},{indexed},{width},{R},{W},{groups},{},{},{validations},{},\
         {samples},{median},{p99},{control},{control_p99}",
        trace.acquired, trace.released, trace.writes
    );
}

macro_rules! cases {
    ($r:literal, $w:literal, $samples:expr) => {{
        const INDEX: bool = ss_use_index($r, $w);
        run::<SsStmWithCounters, SsStm, $r, $w>(1, $samples);
        run::<GroupedSsStmWithCountersFor<Four, INDEX>, GroupedSsStmFor<Four, INDEX>, $r, $w>(
            4, $samples,
        );
    }};
}

fn main() {
    println!(
        "ss_reread,ss_index,index_active,words_per_version,r,w,read_versions,cas_success,\
         releases,validations,writes,samples,hold_median_ns,hold_p99_ns,clock_median_ns,clock_p99_ns"
    );
    cases!(16, 8, 1001);
    cases!(129, 1, 1001);
    cases!(648, 216, 1001);
    cases!(1038, 10, 1001);
}

#[test]
fn partial_groups_and_reused_scratch() {
    cases!(9, 5, 3);
}
