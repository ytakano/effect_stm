//! C09 at the M6-2 benchmark capacities, including the unused cells.
use super::{Inspect, single};
use stm::{Backend, Error, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::bits;

#[path = "../support/m6.rs"]
mod inputs;
use inputs::{N, R, REQUESTS, SplitMix64, W, policy};

fn check<B: Backend>(
    seed: u64,
    index: usize,
    actual: Report<u32>,
    expected: Result<u32, Error>,
    cells: &[u32; N],
) {
    assert_eq!(
        actual,
        single(expected),
        "{} seed={seed} index={index}",
        B::ID
    );
    let snapshot = Inspect::<B>::snapshot::<N>();
    if let Some(slot) = snapshot.iter().zip(cells).position(|(a, b)| a != b) {
        panic!(
            "{} seed={seed} index={index} slot={slot} actual={} expected={}",
            B::ID,
            snapshot[slot],
            cells[slot]
        );
    }
}

fn flip<B: Backend>() {
    let policy = policy(8);
    assert!(bits::bit_flip::K <= policy.instruction_budget());
    for seed in 1..=100 {
        let mut rng = SplitMix64::new(seed, 0);
        let mut cells = [0; N];
        let mut counts = [0u32; 32];
        let db = bits::Stm::<Inspect<B>, N>::new(cells);
        let mut cx = bits::Context::<_, R, W>::new();
        for index in 0..REQUESTS {
            let bit = (rng.next() % 32) as usize;
            let report = bits::bit_flip::bind(&db, db.tvar(0).unwrap(), bit as u32)
                .unwrap()
                .run(&mut cx, policy);
            // The old bit follows from the number of preceding flips alone.
            let old = counts[bit] % 2;
            counts[bit] += 1;
            if old == 0 {
                cells[0] += 1 << bit;
            } else {
                cells[0] -= 1 << bit;
            }
            check::<B>(seed, index, report, Ok(old), &cells);
        }
        assert!(counts.iter().all(|&m| m >= 2), "seed={seed} {counts:?}");
        assert_eq!(db.into_values(), cells, "{} seed={seed}", B::ID);
    }
    println!(
        "bit-flip {} seeds=1..=100 requests={REQUESTS} cells={N} R={R} W={W}",
        B::ID
    );
}

#[test]
fn m6_bit_flip() {
    flip::<GlobalLock>();
    flip::<Tl2>();
    flip::<Norec>();
}
