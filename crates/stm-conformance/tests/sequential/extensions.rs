//! Each seed gets a fresh store. Compare the report and every cell after
//! every operation, including errors. No compiler or reference code is used.
use super::inspect::Inspect;
use stm::{Backend, Error, Policy, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
use stm_workloads::bits;

struct Samples(u64);

impl Samples {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as u32
    }
}

fn single(result: Result<u32, Error>) -> Report<u32> {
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
        let db = bits::Stm::<Inspect<B>, 1>::new([value]);
        let mut cx = bits::Context::<_, 1, 1>::new();
        for i in 0..2000 {
            let cell = db.tvar(0).unwrap();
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

fn after_write<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    for seed in 1..=100 {
        let mut samples = Samples(seed);
        let mut cell = 0;
        let db = bits::Stm::<Inspect<B>, 1>::new([cell]);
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
            let actual = bits::after_write::bind(&db, db.tvar(0).unwrap(), op, a, b)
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
