//! This complete example also builds unchanged at the pre-wait revision.
#![forbid(unsafe_code)]

#[path = "../tests/support/backends.rs"]
pub(crate) mod backends;
use std::{hint::black_box, time::Instant};
use stm::{Backend, Policy, containers::Report};

stm::stm_module! {
    pub mod ticks {
        pub shared { epoch: u32 = 0 }
        pub transaction publish(n: u32) -> u32 {
            write(epoch, n);
            read(epoch)
        }
        pub transaction watch(target: u32) -> u32 {
            let n = read(epoch);
            check(n >= target);
            n
        }
    }
}

pub fn rounds() -> u32 {
    let n = std::env::args()
        .nth(1)
        .map_or(10_000, |n| n.parse().unwrap());
    assert!((1..=1_000_000).contains(&n), "expected 1..=1000000 rounds");
    n
}

pub fn policy() -> Policy {
    Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

pub fn updates<B: Backend>(case: &str, n: u32, mut submit: impl FnMut(u32) -> Report<u32>) {
    let start = Instant::now();
    let mut attempts = 0_u64;
    let mut conflicts = 0_u64;
    for epoch in 1..=2 * n {
        let r = black_box(submit(black_box(epoch)));
        assert_eq!(r.result, Ok(epoch));
        attempts += u64::from(r.attempts);
        conflicts += u64::from(r.conflicts);
    }
    let duration = start.elapsed();
    println!(
        "rate backend={} case={case} updates={} successes={} attempts={attempts} conflicts={conflicts} elapsed_ns={} updates_s={:.0}",
        B::ID,
        2 * n,
        2 * n,
        duration.as_nanos(),
        f64::from(2 * n) / duration.as_secs_f64()
    );
}

fn ordinary<B: Backend>(n: u32) {
    let db = ticks::Stm::<B>::new().unwrap();
    let mut cx = ticks::Context::<B>::new();
    let policy = policy();
    updates::<B>("ordinary", n, |epoch| {
        ticks::publish::bind(&db, epoch)
            .unwrap()
            .run(&mut cx, policy)
    });
    assert_eq!(db.into_values().epoch, 2 * n);
}

pub fn main() {
    let n = rounds();
    backends::for_backends!(B => ordinary::<B>(n));
}
