//! Separate host probe with a deterministic busy second lock.
#![forbid(unsafe_code)]
use std::{cell::Cell, hint::black_box, time::Instant};
use stm_backends::{
    Tl2, Tl2Wide,
    model::{self, Observer, SegmentFixture, Step},
};
use stm_host::Store;
use stm_spi::{Attempt, ConflictReason, Fault, SegmentGuard, SegmentedBackend, SegmentedStore};

const BUSY: Result<(), Fault> = Err(Fault::Conflict(ConflictReason::WriteLock));
const WARMUP: usize = 100;
const SAMPLES: usize = 1001;

fn fixture<B: SegmentedBackend>(busy: bool, locked: fn(u32) -> B::Cell) -> Store<B, 14, 5> {
    let mut db = Store::<B, 14, 5>::try_new([0; 14], 2, &[&[0; 2][..]; 5]).unwrap();
    if busy {
        db.probe_replace_second(locked(0));
    }
    db
}

#[inline(never)]
fn marker() {
    black_box(());
}

#[inline(never)]
fn warm_stack() {
    black_box(&mut [0_u8; 1024 * 1024]);
}

#[inline(never)]
fn attempt<B: SegmentedBackend>(
    db: &Store<B, 14, 5>,
    cx: &mut B::Scratch<14, 10>,
    n: usize,
    value: u32,
) -> Result<(), Fault> {
    let tx = db.begin(cx).unwrap();
    update(tx, n, value)
}

fn update(mut tx: impl Attempt, n: usize, value: u32) -> Result<(), Fault> {
    black_box(tx.read(14)?);
    for i in (0..n).rev() {
        tx.write(14 + i, value + i as u32)?;
    }
    tx.commit()
}

fn verify<B: SegmentFixture>(
    mut db: Store<B, 14, 5>,
    cx: &mut B::Scratch<14, 10>,
    n: usize,
    busy: bool,
    value: u32,
) {
    if busy {
        let old = db.probe_replace_second(B::init_cell(0));
        assert_eq!(B::cell_image(&old), (0, 1));
    }
    let mut tx = db.begin(cx).unwrap();
    for i in 0..10 {
        let expected = if i < n && !busy { value + i as u32 } else { 0 };
        assert_eq!(tx.read(14 + i), Ok(expected));
    }
    tx.commit().unwrap();
    attempt(&db, cx, n, 100).unwrap();
}

fn stack<B: SegmentFixture>(locked: fn(u32) -> B::Cell) {
    let mut cx = B::scratch::<14, 10>();
    for n in [4, 10] {
        for busy in [false, true] {
            let db = fixture::<B>(busy, locked);
            marker();
            let result = attempt(&db, &mut cx, black_box(n), 1);
            marker();
            assert_eq!(result, if busy { BUSY } else { Ok(()) });
            verify(db, &mut cx, n, busy, 1);
        }
    }
}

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

struct Probe;
impl Observer for Probe {
    fn step(step: Step) {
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
                // A sole CAS implies rollback. Success includes the clock CAS.
                if window.stores
                    == if window.cas == 1 {
                        1
                    } else {
                        2 * window.cas.saturating_sub(1)
                    }
                {
                    window.released = Some(Instant::now());
                }
            }
            Step::Load(_) | Step::Load64(_) | Step::Candidate(..) => return,
            _ => window.invalid = true,
        }
        CLOCK.set(window);
    }
}

fn report(id: &str, n: usize, busy: bool, mut trial: impl FnMut(u32) -> u128) {
    let mut samples = [0; SAMPLES];
    for i in 1..=WARMUP + SAMPLES {
        let elapsed = trial(i as u32);
        if i > WARMUP {
            samples[i - WARMUP - 1] = elapsed;
        }
    }
    samples.sort_unstable();
    let [median, p95, max] = [50, 95, 100].map(|p| samples[(p * SAMPLES).div_ceil(100) - 1]);
    println!("{id},{n},{busy},{median},{p95},{max}");
}

fn hold<B: SegmentFixture>(locked: fn(u32) -> B::Cell) {
    let mut cx = B::scratch::<14, 10>();
    for n in [4, 10] {
        for busy in [false, true] {
            let db = fixture::<B>(busy, locked);
            report(B::ID, n, busy, |value| {
                CLOCK.set(Window::default());
                let result = attempt(&db, &mut cx, n, value);
                let sample = CLOCK.take();
                assert_eq!(result, if busy { BUSY } else { Ok(()) });
                assert!(!sample.invalid);
                assert_eq!(sample.cas, if busy { 1 } else { n + 1 });
                assert_eq!(sample.stores, if busy { 1 } else { 2 * n });
                sample
                    .released
                    .unwrap()
                    .checked_duration_since(sample.acquired.unwrap())
                    .unwrap()
                    .as_nanos()
            });
            verify(db, &mut cx, n, busy, (WARMUP + SAMPLES) as u32);
        }
    }
}

#[derive(Default)]
struct Counts {
    gets: Cell<usize>,
    live: Cell<usize>,
    peak: Cell<usize>,
}

struct Table<'a, C>(&'a [C], &'a Counts);
struct Pin<'a, C>(&'a C, &'a Counts);

impl<C> std::ops::Deref for Pin<'_, C> {
    type Target = C;
    fn deref(&self) -> &C {
        self.0
    }
}

impl<C> Drop for Pin<'_, C> {
    fn drop(&mut self) {
        self.1.live.set(self.1.live.get() - 1);
    }
}

impl<C> SegmentGuard<C> for Table<'_, C> {
    type Cell<'a>
        = Pin<'a, C>
    where
        Self: 'a,
        C: 'a;
    fn cell(&self, offset: usize) -> Option<Pin<'_, C>> {
        let cell = self.0.get(offset)?;
        self.1.gets.set(self.1.gets.get() + 1);
        self.1.live.set(self.1.live.get() + 1);
        self.1.peak.set(self.1.peak.get().max(self.1.live.get()));
        Some(Pin(cell, self.1))
    }
}

fn counts<B: SegmentFixture>(locked: fn(u32) -> B::Cell, candidate: bool) {
    for n in [4, 10] {
        for busy in [false, true] {
            let store = B::init([0; 14]);
            let mut cells = [0; 10].map(B::init_cell);
            if busy {
                cells[1] = locked(0);
            }
            let mut cx = B::scratch::<14, 10>();
            let stats = Counts::default();
            let tx = B::begin_with_segments(&store, &mut cx, Table(&cells, &stats)).unwrap();
            let result = update(tx, n, 1);
            assert_eq!(result, if busy { BUSY } else { Ok(()) });
            assert_eq!(stats.live.get(), 0);
            let (gets, peak) = match (candidate, busy) {
                (false, false) => (3 * n + 2, n),
                (true, false) => (2 * n + 2, n + 1),
                (false, true) => (n + 4, 1),
                (true, true) => (n + 3, 2),
            };
            assert_eq!((stats.gets.get(), stats.peak.get()), (gets, peak));
            assert_eq!(B::fixed_image(&store).0, u64::from(!busy));
            for (i, cell) in cells.iter().enumerate() {
                let expected = if busy {
                    (0, u64::from(i == 1))
                } else if i < n {
                    (1 + i as u32, 2)
                } else {
                    (0, 0)
                };
                assert_eq!(B::cell_image(cell), expected);
            }
            println!("{},{n},{busy},{gets},{peak}", B::ID);
        }
    }
}

fn main() {
    warm_stack();
    match std::env::args().nth(1).as_deref() {
        Some("stack") => {
            stack::<Tl2>(model::tl2_locked_cell);
            stack::<Tl2Wide>(model::tl2_wide_locked_cell);
        }
        Some(mode @ ("base" | "pins")) => {
            println!("backend,w,busy,lookups,peak");
            counts::<Tl2>(model::tl2_locked_cell, mode == "pins");
            counts::<Tl2Wide>(model::tl2_wide_locked_cell, mode == "pins");
        }
        Some("hold") => {
            println!("backend,w,busy,p50_ns,p95_ns,max_ns");
            report("clock", 0, false, |_| {
                let start = Instant::now();
                Instant::now()
                    .checked_duration_since(start)
                    .unwrap()
                    .as_nanos()
            });
            hold::<model::Tl2<Probe>>(model::tl2_locked_cell);
            hold::<model::Tl2Wide<Probe>>(model::tl2_wide_locked_cell);
        }
        _ => panic!("mode must be stack, base, pins, or hold"),
    }
}
