//! Each seed gets a fresh store. Compare the report and every cell after
//! every operation, including errors. No compiler or reference code is used.
use super::inspect::Inspect;
use stm::{Backend, Error, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::explicit::bits;

struct Samples(u64);

impl Samples {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as u32
    }
}

fn single<T>(result: Result<T, Error>) -> Report<T> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

fn operators<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    for seed in 1..=100 {
        let mut sample = Samples(seed);
        let mut value = 0;
        let db =
            bits::Stm::<Inspect<B>>::with_layout(bits::Layout::fixed::<u32, 1>([value])).unwrap();
        let mut cx = bits::Context::<_, 1, 1>::new();
        for i in 0..2000 {
            let cell = db.values().at(0).unwrap();
            let bit = sample.next() % 34;
            let expected = if bit >= 32 {
                Err(Error::Arithmetic)
            } else {
                let prior = (value >> bit) & 1;
                if prior == 0 {
                    value += 1 << bit;
                } else if i % 2 == 0 {
                    value -= 1 << bit;
                }
                Ok(prior)
            };
            let actual = if i % 2 == 0 {
                bits::bit_flip::bind(&db, cell, bit)
                    .unwrap()
                    .run(&mut cx, policy)
            } else {
                bits::test_and_set::bind(&db, cell, bit)
                    .unwrap()
                    .run(&mut cx, policy)
            };
            assert_eq!(actual, single(expected), "{} seed={seed} index={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                [value],
                "{} seed={seed} index={i}",
                B::ID
            );
        }
        assert_eq!(db.into_values(), [value]);
    }
}

#[test]
fn c09_bit_flip_and_test_and_set() {
    operators::<GlobalLock>();
    operators::<Tl2>();
    operators::<Norec>();
}

#[cfg(feature = "wide")]
#[path = "m6.rs"]
mod m6;

fn after_write<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    for seed in 1..=100 {
        let mut samples = Samples(seed);
        let mut cell = 0;
        let db =
            bits::Stm::<Inspect<B>>::with_layout(bits::Layout::fixed::<u32, 1>([cell])).unwrap();
        let mut cx = bits::Context::<_, 0, 1>::new();
        for i in 0..1000 {
            let which = samples.next() % 6;
            let guard = bits::guarded::bind(&db, which)
                .unwrap()
                .run(&mut cx, policy);
            let result = if which == 5 {
                Ok(0)
            } else {
                Err(Error::Arithmetic)
            };
            assert_eq!(guard, single(result), "{} seed={seed} index={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                [cell],
                "{} seed={seed} index={i}",
                B::ID
            );
            let op = samples.next() % 10;
            let a = samples.next();
            let b = samples.next() % 35;
            let result = match op {
                0 => a.checked_mul(b),
                1 => a.checked_div(b),
                2 => a.checked_rem(b),
                3 => Some(a & b),
                4 => Some(a | b),
                5 => Some(a ^ b),
                6 => Some(u32::MAX - a),
                7 => a.checked_shl(b),
                8 => a.checked_shr(b),
                _ => Some(u32::from(a >= b)),
            }
            .ok_or(Error::Arithmetic);
            if result.is_ok() {
                cell = a;
            }
            let actual = bits::after_write::bind(&db, db.values().at(0).unwrap(), op, a, b)
                .unwrap()
                .run(&mut cx, policy);
            assert_eq!(actual, single(result), "{} seed={seed} index={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                [cell],
                "{} seed={seed} index={i}",
                B::ID
            );
        }
        assert_eq!(db.into_values(), [cell]);
    }
}

#[test]
fn c09_arithmetic_after_a_tentative_write() {
    after_write::<GlobalLock>();
    after_write::<Tl2>();
    after_write::<Norec>();
}

#[path = "../oracle/ring.rs"]
mod fifo;
use stm_workloads::explicit::ring;

fn queues<B: Backend>() {
    macro_rules! check {
        ($len:literal, $push:ident, $pop:ident) => {{
            const L: usize = $len;
            let policy = Policy::max_attempts(3).unwrap();
            for seed in 1..=100 {
                let mut samples = Samples(seed);
                let mut initial = [0; L + 2];
                initial[L] = (L - 1) as u32;
                initial[L + 1] = (L - 1) as u32;
                let mut queue = fifo::Ring::new(initial);
                let db =
                    ring::Stm::<Inspect<B>>::with_layout(ring::Layout::fixed::<u32, _>(initial))
                        .unwrap();
                let mut cx = ring::Context::<_, 3, 2>::new();
                let mut left = [1000; 2];
                for index in 0..2000 {
                    let mut op = (samples.next() & 1) as usize;
                    if left[op] == 0 {
                        op = 1 - op;
                    }
                    left[op] -= 1;
                    let item = (op == 0).then_some(index + 1);
                    let expected = queue.apply(item);
                    let q = db.values().slice::<$len>(0).unwrap();
                    let h = db.values().at(L).unwrap();
                    let t = db.values().at(L + 1).unwrap();
                    let actual = match item {
                        Some(x) => ring::$push::bind(&db, q, h, t, x)
                            .unwrap()
                            .run(&mut cx, policy),
                        None => ring::$pop::bind(&db, q, h, t).unwrap().run(&mut cx, policy),
                    };
                    assert_eq!(
                        actual,
                        single(expected),
                        "{} L={L} seed={seed} index={index}",
                        B::ID
                    );
                    assert_eq!(
                        Inspect::<B>::snapshot(),
                        queue.cells,
                        "{} L={L} seed={seed} index={index}",
                        B::ID
                    );
                }
                assert_eq!(left, [0, 0]);
                assert_eq!(db.into_values(), queue.cells);
            }
        }};
    }
    check!(3, enqueue3, dequeue3);
    check!(256, enqueue, dequeue);
}

#[test]
fn c09_ring_global() {
    queues::<GlobalLock>();
}
#[test]
fn c09_ring_tl2() {
    queues::<Tl2>();
}
#[test]
fn c09_ring_norec() {
    queues::<Norec>();
}

fn failed_enqueue<B: Backend, const W: usize>(budget: u32, error: Error) {
    let mut cells = [0; 258];
    cells[254..].copy_from_slice(&[71, 99, 254, 255]);
    let db = ring::Stm::<Inspect<B>>::with_layout(ring::Layout::fixed::<u32, _>(cells)).unwrap();
    let mut cx = ring::Context::<_, 3, W>::new();
    let policy = Policy::max_attempts(8).unwrap();
    let q = db.values().slice(0).unwrap();
    let h = db.values().at(256).unwrap();
    let t = db.values().at(257).unwrap();
    let push = ring::enqueue::bind(&db, q, h, t, 13).unwrap();
    assert_eq!(
        push.run(&mut cx, policy.with_instruction_budget(budget)),
        single(Err(error))
    );
    assert_eq!(Inspect::<B>::snapshot(), cells);

    // The next request fits even with W=1. It must see the old front
    // and must not publish either write from the previous request.
    let pop = ring::dequeue::bind(
        &db,
        db.values().slice(0).unwrap(),
        db.values().at(256).unwrap(),
        db.values().at(257).unwrap(),
    )
    .unwrap();
    assert_eq!(pop.run(&mut cx, policy), single(Ok(71)));
    cells[256] = 255;
    assert_eq!(db.into_values(), cells);
}

#[test]
fn ring_discards_buffered_writes_and_reuses_context() {
    fn check<B: Backend>() {
        failed_enqueue::<B, 1>(256, Error::WriteFull);
        failed_enqueue::<B, 2>(ring::enqueue::K - 1, Error::Budget);
    }
    check::<GlobalLock>();
    check::<Tl2>();
    check::<Norec>();
}

fn aliases<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    for seed in 1..=100 {
        let mut sample = Samples(seed);
        // Slots 5..8 keep all three valid indices available even after
        // repeated writes of 7 and 8 into the overlapping arrays.
        let mut cells = [0, 1, 2, 3, 4, 0, 1, 2, 3, u32::MAX];
        let mut copies = [0usize; 2];
        let db =
            ring::Stm::<Inspect<B>>::with_layout(ring::Layout::fixed::<u32, _>(cells)).unwrap();
        let mut cx = ring::Context::<_, 3, 2>::new();
        for i in 0..1000 {
            let slot = (sample.next() % 10) as usize;
            let src = (sample.next() % 10) as usize;
            let index = cells[slot];
            let result = if index < 3 {
                cells[index as usize] = cells[src];
                let after = cells[slot];
                if after < 3 {
                    Ok(cells[after as usize])
                } else {
                    // The index cell can itself be the write destination.
                    cells[slot] = index;
                    Err(Error::OutOfBounds)
                }
            } else {
                Err(Error::OutOfBounds)
            };
            copies[usize::from(result.is_ok())] += 1;
            let actual = ring::copy_at::bind(
                &db,
                db.values().slice(0).unwrap(),
                db.values().at(slot).unwrap(),
                db.values().at(src).unwrap(),
            )
            .unwrap()
            .run(&mut cx, policy);
            assert_eq!(actual, single(result), "{} seed={seed} index={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                cells,
                "{} seed={seed} index={i}",
                B::ID
            );

            let offset = (sample.next() % 5) as usize;
            let index = sample.next() % 4;
            let result = if index < 3 {
                cells[index as usize] = 7;
                cells[offset] = 8;
                Ok(cells[index as usize] + if slot == index as usize { 100 } else { 0 })
            } else {
                Err(Error::OutOfBounds)
            };
            let actual = ring::alias::bind(
                &db,
                db.values().slice(0).unwrap(),
                db.values().slice(offset).unwrap(),
                db.values().at(slot).unwrap(),
                index,
            )
            .unwrap()
            .run(&mut cx, policy);
            assert_eq!(actual, single(result), "{} seed={seed} index={i}", B::ID);
            assert_eq!(
                Inspect::<B>::snapshot(),
                cells,
                "{} seed={seed} index={i}",
                B::ID
            );
        }
        assert!(copies.iter().all(|&n| n >= 100), "seed={seed} {copies:?}");
        assert_eq!(db.into_values(), cells);
    }
}

#[test]
fn c09_overlapping_arrays_and_indirect_copy() {
    aliases::<GlobalLock>();
    aliases::<Tl2>();
    aliases::<Norec>();
}

#[path = "loops.rs"]
mod loop_cases;

#[path = "nodes.rs"]
mod node_cases;

#[path = "pools.rs"]
mod pool_cases;

#[path = "words.rs"]
mod words;

#[path = "structures.rs"]
mod structures;

#[path = "values.rs"]
mod values;

#[path = "quota.rs"]
mod quota;

#[path = "integers.rs"]
mod integers;

#[path = "readings.rs"]
mod readings;

#[path = "../support/fixture.rs"]
mod fixture;

#[path = "chains.rs"]
mod chains;

#[path = "typed_words.rs"]
mod typed_words;

#[path = "catalog.rs"]
mod catalog;

#[path = "samples.rs"]
mod samples;
