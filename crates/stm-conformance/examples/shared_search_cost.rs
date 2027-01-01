//! Run one capacity per process to keep Linux's resident high-water mark separate.
//! Measure initialization on a separate buffer in a separate process.
#![forbid(unsafe_code)]

use std::{hint::black_box, mem::size_of, time::Instant};
use stm::{
    Policy,
    containers::{Context, LocalBitSet, LocalQueue},
};
use stm_backends::SsStm;

macro_rules! graph {
    ($name:ident, $n:tt) => {
        stm::stm_module! {
            pub mod $name {
                pub shared { edges: [u32; 4] = [10, 5, 10, 5] }
                pub transaction traverse(start: u32) -> u32 {
                    local { queue: Queue<u32, $n>, seen: BitSet<$n>, reached: u32 = start }
                    seen.insert(start);
                    queue.push_back(start);
                    reached = 0;
                    for i in 0..bounded(4, 4) {
                        if queue.is_empty() { break; }
                        let row = read(edges[queue.pop_front()]);
                        for j in 0..4 {
                            if (row & (1 << j)) != 0 {
                                if seen.insert(j) { queue.push_back(j); }
                            }
                        }
                        reached = reached + 1;
                    }
                    reached
                }
            }
        }
    };
}

graph!(small, 32);
graph!(medium, 4096);
graph!(large, 32768);

const ROUNDS: usize = 15;
const BATCH: u32 = 100_000;

fn time(mut operation: impl FnMut()) -> u128 {
    let start = Instant::now();
    for _ in 0..BATCH {
        operation();
    }
    start.elapsed().as_nanos()
}

fn median(mut times: [u128; ROUNDS]) -> f64 {
    times.sort_unstable();
    times[ROUNDS / 2] as f64 / f64::from(BATCH)
}

#[inline(never)]
fn reset(words: &mut [u32], n: u32) {
    let (queue, bits) = words.split_at_mut(n as usize + 2);
    LocalQueue::new(queue).unwrap();
    LocalBitSet::new(bits, n).unwrap();
    // Expose all stores, including zeros above the four reachable positions.
    black_box(words);
}

fn peak_kib() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let high = status.lines().find(|s| s.starts_with("VmHWM:"))?;
    high.split_whitespace().nth(1)?.parse().ok()
}

#[inline(never)]
fn measure_reset<const WORDS: usize>(capacity: u32) {
    let mut words = [0; WORDS];
    for _ in 0..1024 {
        reset(&mut words, capacity);
    }
    let times = std::array::from_fn(|_| time(|| reset(&mut words, capacity)));
    println!("capacity={capacity} reset_ns={:.2}", median(times));
}

macro_rules! measure {
    ($run:ident, $name:ident, $n:expr) => {
        #[inline(never)]
        fn $run(reset_only: bool) {
            use $name::{LOCAL_WORDS, READ_BOUND, Stm, WRITE_BOUND, traverse};
            type Worker = $name::Context<SsStm>;
            type Base = Context<SsStm, READ_BOUND, WRITE_BOUND>;
            if reset_only {
                return measure_reset::<LOCAL_WORDS>($n);
            }
            let _ = peak_kib();
            let mut worker = Worker::new();
            let policy = Policy::max_attempts(1)
                .unwrap()
                .with_instruction_budget(traverse::K);
            let db = Stm::<SsStm>::new().unwrap();
            let call = traverse::bind(&db, black_box(0)).unwrap();
            let request = |cx: &mut Worker| {
                let report = black_box(call.run(cx, policy));
                assert_eq!(report.result, Ok(4));
                assert_eq!(report.attempts, 1);
            };
            for _ in 0..1024 {
                request(&mut worker);
            }
            let warm_peak = peak_kib();
            let traversal = std::array::from_fn(|_| time(|| request(&mut worker)));
            let final_peak = peak_kib();
            println!(
                "capacity={} words={} base_bytes={} worker_bytes={} traversal_ns={:.2} warm_peak_kib={:?} peak_kib={:?}",
                $n, LOCAL_WORDS, size_of::<Base>(), size_of::<Worker>(),
                median(traversal), warm_peak, final_peak
            );
        }
    };
}

measure!(run_small, small, 32);
measure!(run_medium, medium, 4096);
measure!(run_large, large, 32768);

fn main() {
    let mut args = std::env::args().skip(1);
    let reset_only = match args.next().as_deref() {
        Some("reset") => true,
        Some("traverse") => false,
        _ => panic!("expected reset or traverse"),
    };
    match args.next().as_deref() {
        Some("32") => run_small(reset_only),
        Some("4096") => run_medium(reset_only),
        Some("32768") => run_large(reset_only),
        _ => panic!("expected one capacity (32, 4096 or 32768)"),
    }
}
