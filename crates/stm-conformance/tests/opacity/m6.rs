//! Native backends with no shared history or observer.
use std::{sync::Barrier, thread};
use stm::{Backend, ConflictReason, Fault, containers::Failure};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::{
    bits, loops,
    measured::{nodes, ring},
};

#[path = "../support/m6.rs"]
mod inputs;
use inputs::{N, R, REQUESTS, SplitMix64, W, policy};

fn flip<B: Backend>(seed: u64, limit: u32) {
    let db = bits::Stm::<B>::with_initial(bits::Initial { values: [0; N] }).unwrap();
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
            let report = bits::bit_flip::bind(&db, 0, bit as u32)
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
                Err(Failure::RetryLimit { .. }) => {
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
        db.into_values().values,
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

fn queue<B: Backend>(seed: u64, limit: u32) {
    let db = ring::Stm::<B>::with_initial(inputs::ring_state(&inputs::ring_initial())).unwrap();
    let start = Barrier::new(2);
    let policy = policy(limit);
    let worker = |worker| {
        let mut cx = ring::Context::<_, R, W>::new();
        let mut inserted = Vec::with_capacity(REQUESTS / 2);
        let mut taken = Vec::with_capacity(REQUESTS / 2);
        start.wait();
        for (index, item) in inputs::ring_requests(seed, worker).enumerate() {
            let report = inputs::run_ring(&db, &mut cx, policy, item);
            assert!((1..=limit).contains(&report.attempts));
            if matches!(report.result, Err(Failure::RetryLimit { .. })) {
                assert_eq!((report.attempts, report.conflicts), (limit, limit));
                continue;
            }
            assert_eq!(report.conflicts, report.attempts - 1);
            match (item, report.result) {
                (Some(id), Ok(slot @ 0..=255)) => inserted.push((slot, id)),
                (None, Ok(id)) => taken.push(id),
                (_, Err(Failure::Stm(Fault::WouldBlock))) => {}
                _ => panic!(
                    "{} seed={seed} limit={limit} worker={worker} index={index} {report:?}",
                    B::ID
                ),
            }
        }
        (inserted, taken)
    };
    let ((mut inserted, mut taken), (more, rest)) = thread::scope(|scope| {
        let other = scope.spawn(|| worker(1));
        (worker(0), other.join().unwrap())
    });
    inserted.extend(more);
    taken.extend(rest);
    assert!(!inserted.is_empty() || !taken.is_empty());
    let cells = inputs::ring_image(db.into_values());
    let head = taken.len() % 256;
    let tail = (128 + inserted.len()) % 256;
    assert_eq!(cells[256] as usize, head);
    assert_eq!(cells[257] as usize, tail);
    assert!(cells[258..].iter().all(|&x| x == 0));

    // Successful insertions consume consecutive slots in some order.
    let mut slots = [0i32; 256];
    let mut sent: Vec<_> = (1..=128).collect();
    for (index, (slot, id)) in inserted.into_iter().enumerate() {
        slots[(128 + index) % 256] += 1;
        slots[slot as usize] -= 1;
        sent.push(id);
    }
    assert_eq!(slots, [0; 256]);
    let count = (256 + tail - head) % 256;
    taken.extend((0..count).map(|offset| cells[(head + offset) % 256]));
    taken.sort_unstable();
    sent.sort_unstable();
    assert_eq!(taken, sent, "{} seed={seed} limit={limit}", B::ID);
}

#[test]
fn m6_ring_without_a_shared_log() {
    for seed in [11, 29] {
        for limit in [1, 8] {
            queue::<GlobalLock>(seed, limit);
            queue::<Tl2>(seed, limit);
            queue::<Norec>(seed, limit);
        }
    }
}

fn array_sum<B: Backend>(seed: u64, limit: u32) {
    let initial = std::array::from_fn(|slot| slot as u32);
    let db = loops::Stm::<B>::with_initial(loops::Initial { values: initial }).unwrap();
    let start = Barrier::new(2);
    let policy = policy(limit);
    let worker = |id| {
        let mut rng = SplitMix64::new(seed, id);
        let mut cx = loops::Context::<_, R, W>::new();
        let mut commits = 0;
        start.wait();
        for index in 0..REQUESTS {
            let base = rng.sum8_base();
            let report = loops::sum8::bind(&db, base as u32)
                .unwrap()
                .run(&mut cx, policy);
            assert!((1..=limit).contains(&report.attempts));
            // With no writers only the global lock can cause contention.
            assert!(report.conflicts == 0 || B::ID == GlobalLock::ID);
            match report.result {
                Ok(sum) if sum == 8 * base as u32 + 28 => {
                    assert_eq!(report.conflicts, report.attempts - 1);
                    commits += 1;
                }
                Err(Failure::RetryLimit {
                    last: ConflictReason::Begin,
                }) => assert_eq!((report.attempts, report.conflicts), (limit, limit)),
                _ => panic!(
                    "{} seed={seed} limit={limit} worker={id} index={index} base={base} {report:?}",
                    B::ID
                ),
            }
        }
        commits
    };
    let commits = thread::scope(|scope| {
        let other = scope.spawn(|| worker(1));
        worker(0) + other.join().unwrap()
    });
    assert!(commits > 0);
    assert_eq!(
        db.into_values().values,
        initial,
        "{} seed={seed} limit={limit}",
        B::ID
    );
}

#[test]
fn m6_array_sum8_without_a_shared_log() {
    for seed in [11, 29] {
        for limit in [1, 8] {
            array_sum::<GlobalLock>(seed, limit);
            array_sum::<Tl2>(seed, limit);
            array_sum::<Norec>(seed, limit);
        }
    }
}

fn list<B: Backend>(seed: u64, limit: u32) {
    let db = nodes::Stm::<B>::with_initial(inputs::list_state(&inputs::list_cells(0))).unwrap();
    let start = Barrier::new(2);
    let policy = policy(limit);
    let worker = |id| {
        let mut cx = nodes::Context::<_, R, W>::new();
        let mut swaps = 0;
        let mut commits = 0;
        start.wait();
        for (index, key) in inputs::list_requests(seed, id).enumerate() {
            let report = inputs::run_list(&db, &mut cx, policy, key);
            assert!((1..=limit).contains(&report.attempts));
            match report.result {
                Ok(value) if value == u32::from(key != Some(0)) => {
                    assert_eq!(report.conflicts, report.attempts - 1);
                    commits += 1;
                    swaps += usize::from(key.is_none());
                }
                Err(Failure::RetryLimit { last }) => {
                    use ConflictReason::*;
                    assert_eq!((report.attempts, report.conflicts), (limit, limit));
                    let allowed = match B::ID {
                        GlobalLock::ID => last == Begin,
                        Tl2::ID => {
                            last == Read || key.is_none() && matches!(last, Validation | WriteLock)
                        }
                        Norec::ID => {
                            matches!(last, Begin | Read | Validation)
                                || key.is_none() && last == WriteLock
                        }
                        _ => unreachable!(),
                    };
                    assert!(allowed, "{} key={key:?} {report:?}", B::ID);
                }
                _ => panic!(
                    "{} seed={seed} limit={limit} worker={id} index={index} key={key:?} {report:?}",
                    B::ID
                ),
            }
        }
        (commits, swaps)
    };
    let ((a, left), (b, right)) = thread::scope(|scope| {
        let other = scope.spawn(|| worker(1));
        (worker(0), other.join().unwrap())
    });
    assert!(a + b > 0);
    assert_eq!(
        inputs::list_image(db.into_values()),
        inputs::list_cells(left + right),
        "{} seed={seed} limit={limit}",
        B::ID
    );
}

#[test]
fn m6_list8_without_a_shared_log() {
    for seed in [11, 29] {
        for limit in [1, 8] {
            list::<GlobalLock>(seed, limit);
            list::<Tl2>(seed, limit);
            list::<Norec>(seed, limit);
        }
    }
}
