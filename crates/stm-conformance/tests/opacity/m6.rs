//! Native backends with no shared history or observer.
use std::{sync::Barrier, thread};
use stm::{Backend, Error};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::bits;

#[path = "../support/m6.rs"]
mod inputs;
use inputs::{N, R, REQUESTS, SplitMix64, W, policy};

fn flip<B: Backend>(seed: u64, limit: u32) {
    let db = bits::Stm::<B, N>::new([0; N]);
    let start = Barrier::new(2);
    let policy = policy(limit);
    let worker = |id| {
        let mut counts = [(0u32, 0u32); 32];
        let mut mask = 0u32;
        let mut rng = SplitMix64::new(seed, id);
        let mut cx = bits::Context::<_, R, W>::new();
        start.wait();
        for index in 0..REQUESTS {
            let bit = (rng.next() % 32) as usize;
            let report = bits::bit_flip::bind(&db, db.tvar(0).unwrap(), bit as u32)
                .unwrap()
                .run(&mut cx, policy);
            assert!((1..=limit).contains(&report.attempts));
            match report.result {
                Ok(old @ 0..=1) => {
                    assert_eq!(report.conflicts, report.attempts - 1);
                    counts[bit].0 += 1;
                    counts[bit].1 += old;
                    mask ^= 1 << bit;
                }
                Err(Error::RetryLimit { .. }) => {
                    assert_eq!((report.attempts, report.conflicts), (limit, limit));
                }
                _ => panic!(
                    "{} seed={seed} limit={limit} worker={id} index={index} {report:?}",
                    B::ID
                ),
            }
        }
        (counts, mask)
    };
    let ((a, left), (b, right)) = thread::scope(|scope| {
        let other = scope.spawn(|| worker(1));
        (worker(0), other.join().unwrap())
    });
    let mut commits = 0;
    for bit in 0..32 {
        let count = a[bit].0 + b[bit].0;
        commits += count;
        assert_eq!(
            a[bit].1 + b[bit].1,
            count / 2,
            "{} seed={seed} limit={limit} bit={bit}",
            B::ID
        );
    }
    assert!(commits > 0);
    let mut cells = [0; N];
    cells[0] = left ^ right;
    assert_eq!(
        db.into_values(),
        cells,
        "{} seed={seed} limit={limit}",
        B::ID
    );
}

#[test]
fn m6_bit_flip_without_a_shared_log() {
    for seed in [11, 29] {
        for limit in [1, 8] {
            flip::<GlobalLock>(seed, limit);
            flip::<Tl2>(seed, limit);
            flip::<Norec>(seed, limit);
        }
    }
}
