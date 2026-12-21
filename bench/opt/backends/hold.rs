//! Single-writer TL2 probe for stm-conformance, built separately from stm-bench.
#![forbid(unsafe_code)]

use std::{cell::Cell, hint::black_box, time::Instant};
use stm_backends::model::{Observer, Step, Tl2, Tl2Wide};
use stm_spi::{Attempt, Backend, SegmentedBackend, SegmentedStore};

#[derive(Clone, Copy, Default)]
struct Window {
    acquired: Option<Instant>,
    released: Option<Instant>,
    cas: usize,
    stores: usize,
    invalid: bool,
}

thread_local! {
    static CLOCK: Cell<Window> = Cell::default();
}

struct Probe<const W: usize>;
impl<const W: usize> Observer for Probe<W> {
    fn step(step: Step) {
        // Only TL2 blind writes, with W distinct locks and one clock CAS.
        // Report errors after commit, never from inside the observer.
        let mut window = CLOCK.get();
        match step {
            Step::Cas(Ok(_)) | Step::Cas64(Ok(_)) => {
                if window.cas == 0 {
                    window.acquired = Some(Instant::now());
                }
                window.cas = window.cas.saturating_add(1);
                window.invalid |= window.stores != 0;
            }
            Step::Store(_) | Step::Store64(_) => {
                window.stores = window.stores.saturating_add(1);
                if window.stores == 2 * W {
                    window.released = Some(Instant::now());
                }
                window.invalid |= window.cas != W + 1;
            }
            Step::Load(_) | Step::Load64(_) => return,
            _ => window.invalid = true,
        }
        CLOCK.set(window);
    }
}

const WARMUP: usize = 100;
const SAMPLES: usize = 1001;
const LAST: u32 = (WARMUP + SAMPLES) as u32;

fn commit<const W: usize>(mut tx: impl Attempt, slots: [usize; W], value: u32) -> u128 {
    for slot in slots {
        tx.write(black_box(slot), black_box(value + slot as u32))
            .unwrap();
    }
    CLOCK.set(Window::default());
    tx.commit().unwrap();
    let sample = CLOCK.take();
    assert!(!sample.invalid);
    assert_eq!(sample.cas, W + 1);
    assert_eq!(sample.stores, 2 * W);
    sample
        .released
        .unwrap()
        .checked_duration_since(sample.acquired.unwrap())
        .unwrap()
        .as_nanos()
}

fn report(id: &str, layout: &str, mut trial: impl FnMut(u32) -> u128) {
    let mut samples = [0; SAMPLES];
    for n in 1..=WARMUP + SAMPLES {
        let elapsed = trial(n as u32);
        if n > WARMUP {
            samples[n - WARMUP - 1] = elapsed;
        }
    }
    samples.sort_unstable();
    let [median, p95, max] = [50, 95, 100].map(|p| samples[(p * SAMPLES).div_ceil(100) - 1]);
    println!("{id},{layout},{median},{p95},{max}");
}

fn fixed<B: Backend>() {
    let db = B::init([0; 1024]);
    let mut cx = B::scratch::<16, 8>();
    report(B::ID, "fixed", |n| {
        commit(B::begin(&db, &mut cx).unwrap(), [1, 0], n)
    });
    let mut expected = [0; 1024];
    expected[..2].copy_from_slice(&[LAST, LAST + 1]);
    assert_eq!(B::into_values(db), expected);
}

fn segmented<B: SegmentedBackend>() {
    let db = stm_host::Store::<B, 14, 2>::try_new([0; 14], 2, &[&[0; 2], &[0; 2]]).unwrap();
    let mut cx = B::scratch::<14, 10>();
    report(B::ID, "segmented", |n| {
        commit(db.begin(&mut cx).unwrap(), [16, 17, 14, 15], n)
    });
    let mut tx = db.begin(&mut cx).unwrap();
    for slot in 14..18 {
        assert_eq!(tx.read(slot), Ok(LAST + slot as u32));
    }
    tx.commit().unwrap();
}

fn main() {
    println!("backend,layout,p50_ns,p95_ns,max_ns");
    report("clock", "empty", |_| {
        let start = Instant::now();
        Instant::now()
            .checked_duration_since(start)
            .unwrap()
            .as_nanos()
    });
    fixed::<Tl2<Probe<2>>>();
    fixed::<Tl2Wide<Probe<2>>>();
    segmented::<Tl2<Probe<4>>>();
    segmented::<Tl2Wide<Probe<4>>>();
}
