//! Empty operations through both clocks used by the diagnostic build.
#![forbid(unsafe_code)]

use app_instruments::{Timer, verify};
use serde_json::{Value, json};
use std::hint::black_box;
use std::time::Instant;

const COUNT: usize = 65_536;

fn samples(mut read: impl FnMut() -> u64) -> Value {
    let mut ns = Vec::with_capacity(COUNT);
    let start = Instant::now();
    for _ in 0..COUNT {
        ns.push(read());
    }
    let elapsed = start.elapsed();
    ns.sort_unstable();
    let q = |pct: usize| ns[(COUNT * pct).div_ceil(100) - 1];
    json!({"p50_ns":q(50),"p99_ns":q(99),"batch_ns":elapsed.as_nanos()})
}

fn main() {
    let cpu: usize = std::env::args().nth(1).unwrap().parse().unwrap();
    let mut timer = Timer::start(cpu);
    let tsc = samples(|| {
        let start = timer.begin();
        black_box(());
        timer.end(start)
    });
    let clocks = [timer.finish()];
    assert_eq!(verify(&[cpu], &clocks).unwrap(), COUNT);
    let instant = samples(|| {
        let start = Instant::now();
        black_box(());
        u64::try_from(start.elapsed().as_nanos()).unwrap()
    });
    let data = json!({"cpus":[cpu],"clocks":clocks,"samples":COUNT,"tsc":tsc,"instant":instant});
    println!("{data}");
}
