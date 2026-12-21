//! C09 at the M6-2 benchmark capacities, including the unused cells.
use super::Inspect;
use stm::{
    Backend, Error, Fault,
    containers::{Failure, Report},
};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::{
    bits, loops,
    measured::{nodes, ring},
};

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
        Report {
            attempts: 1,
            conflicts: 0,
            reasons: [0; 5],
            shortage: None,
            result: expected.map_err(|e| match e {
                Error::WouldBlock => Failure::Stm(Fault::WouldBlock),
                _ => panic!("unexpected oracle failure {e:?}"),
            }),
        },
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
        let db = bits::Stm::<Inspect<B>>::with_initial(bits::Initial { values: cells }).unwrap();
        let mut cx = bits::Context::<_, R, W>::new();
        for index in 0..REQUESTS {
            let bit = (rng.next() % 32) as usize;
            let report = bits::bit_flip::bind(&db, 0, bit as u32)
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
        assert_eq!(db.into_values().values, cells, "{} seed={seed}", B::ID);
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

fn queue<B: Backend>() {
    let policy = policy(8);
    assert!(ring::enqueue::K.max(ring::dequeue::K) <= policy.instruction_budget());
    for seed in 1..=100 {
        let mut cells = inputs::ring_initial();
        let mut fifo = super::fifo::Ring::<258>::new(cells[..258].try_into().unwrap());
        let db = ring::Stm::<Inspect<B>>::with_initial(inputs::ring_state(&cells)).unwrap();
        let mut cx = ring::Context::<_, R, W>::new();
        let mut requests = 0;
        for item in inputs::ring_requests(seed, 0) {
            let report = inputs::run_ring(&db, &mut cx, policy, item);
            let expected = fifo.apply(item);
            cells[..258].copy_from_slice(&fifo.cells);
            check::<B>(seed, requests, report, expected, &cells);
            requests += 1;
        }
        assert_eq!(requests, REQUESTS);
        assert_eq!(
            inputs::ring_image(db.into_values()),
            cells,
            "{} seed={seed}",
            B::ID
        );
    }
    println!(
        "ring {} seeds=1..=100 requests={REQUESTS} cells={N} R={R} W={W}",
        B::ID
    );
}

#[test]
fn m6_ring() {
    queue::<GlobalLock>();
    queue::<Tl2>();
    queue::<Norec>();
}

fn array_sum<B: Backend>() {
    let policy = policy(8);
    assert!(loops::sum8::K <= policy.instruction_budget());
    let cells = std::array::from_fn(|slot| slot as u32);
    let mut seen = [false; N / 8];
    for seed in 1..=100 {
        let mut rng = SplitMix64::new(seed, 0);
        let db = loops::Stm::<Inspect<B>>::with_initial(loops::Initial { values: cells }).unwrap();
        let mut cx = loops::Context::<_, R, W>::new();
        for index in 0..REQUESTS {
            let base = rng.sum8_base();
            seen[base / 8] = true;
            let report = loops::sum8::bind(&db, base as u32)
                .unwrap()
                .run(&mut cx, policy);
            let expected = cells[base..base + 8].iter().sum();
            check::<B>(seed, index, report, Ok(expected), &cells);
        }
        assert_eq!(db.into_values().values, cells, "{} seed={seed}", B::ID);
    }
    assert!(seen.into_iter().all(|visited| visited));
    println!(
        "array-sum8 {} seeds=1..=100 requests={REQUESTS} cells={N} R={R} W={W}",
        B::ID
    );
}

#[test]
fn m6_array_sum8() {
    array_sum::<GlobalLock>();
    array_sum::<Tl2>();
    array_sum::<Norec>();
}

fn list<B: Backend>() {
    let policy = policy(8);
    assert!(nodes::contains8::K.max(nodes::swap_front::K) <= policy.instruction_budget());
    for seed in 1..=100 {
        let mut cells = inputs::list_cells(0);
        let db = nodes::Stm::<Inspect<B>>::with_initial(inputs::list_state(&cells)).unwrap();
        let mut cx = nodes::Context::<_, R, W>::new();
        let mut swaps = 0;
        let mut counts = [0; 9];
        for (index, key) in inputs::list_requests(seed, 0).enumerate() {
            let report = inputs::run_list(&db, &mut cx, policy, key);
            let expected = match key {
                Some(k) => {
                    counts[k as usize] += 1;
                    u32::from((1..=8).contains(&k))
                }
                None => {
                    swaps += 1;
                    cells = inputs::list_cells(swaps);
                    1
                }
            };
            check::<B>(seed, index, report, Ok(expected), &cells);
        }
        assert_eq!(swaps, REQUESTS / 10);
        assert_eq!(counts, [REQUESTS / 10; 9]);
        assert_eq!(
            inputs::list_image(db.into_values()),
            cells,
            "{} seed={seed}",
            B::ID
        );
    }
    println!(
        "list8 {} seeds=1..=100 requests={REQUESTS} cells={N} R={R} W={W}",
        B::ID
    );
}

#[test]
fn m6_list8() {
    list::<GlobalLock>();
    list::<Tl2>();
    list::<Norec>();
}
