//! Independent array calculations and reuse of the same worker after failure.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;
#[path = "support/batch.rs"]
mod batches;

use stm::{Backend, Error, Policy, Report};
use stm_workloads::explicit::{batch, long};

fn once(result: Result<u32, Error>) -> Report<u32> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

fn batch_cases<B: Backend>() {
    let initial = std::array::from_fn::<u32, 16, _>(|i| i as u32 + 10);
    let db = batch::Stm::<B>::with_layout(batch::Layout::fixed(initial)).unwrap();
    let mut cx = batch::Context::<B, 16, 1>::new();
    let s = |i| db.values().at(i).unwrap();
    let policy = Policy::max_attempts(3).unwrap();
    let mut cells = initial;
    macro_rules! run {
        ($tx:ident, $count:expr) => {{
            use batch::$tx as tx;
            let salt = 65520;
            let mut x =
                (u64::from(salt) + cells.iter().map(|&v| u64::from(v)).sum::<u64>()) % 65521;
            for _ in 0..$count {
                x = (x * x + u64::from(salt)) % 65521;
            }
            let x = x as u32;
            let mut call = |limit, k| {
                tx::bind(
                    &db,
                    s(0),
                    s(1),
                    s(2),
                    s(3),
                    s(4),
                    s(5),
                    s(6),
                    s(7),
                    s(8),
                    s(9),
                    s(10),
                    s(11),
                    s(12),
                    s(13),
                    s(14),
                    s(15),
                    salt,
                    limit,
                )
                .unwrap()
                .run(&mut cx, policy.with_instruction_budget(k))
            };
            assert_eq!(call(x, tx::K - 1), once(Err(Error::Budget)));
            assert!(x > 0);
            assert_eq!(call(x - 1, tx::K), once(Err(Error::Aborted(1))));
            assert_eq!(call(x, tx::K), once(Ok(x)));
            cells[0] += 1 + (x & 1);
        }};
    }
    run!(mix7, 7);
    run!(direct10, 10);
    run!(mix64, 64);
    run!(mix512, 512);
    run!(mix4096, 4096);
    run!(mix32768, 32768);
    assert_eq!(db.into_values(), cells);
}

#[test]
fn long_computation_rejection_and_reuse() {
    backends::for_backends!(B => batch_cases::<B>());
}

fn batch_model<B: Backend>() {
    use batches::{OPS, Request};
    let policy = Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(batch::mix32768::K);
    for seed in 1u32..=100 {
        let mut state = seed;
        let mut cells = [0; 16];
        let db = batch::Stm::<B>::with_layout(batch::Layout::fixed(cells)).unwrap();
        let mut cx = batch::Context::new();
        for i in 0..1_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            // Include each long transaction once per seed, then vary the
            // shorter requests to keep debug runs bounded.
            let request = Request {
                op: OPS.get(i).copied().unwrap_or(OPS[state as usize % 5]),
                start: (state >> 8) as usize % 16,
                salt: state % 65521,
                limit: if state & 1 == 0 { 65520 } else { 20000 },
            };
            let expected = request.apply(&mut cells);
            assert_eq!(
                request.run(&db, &mut cx, policy),
                once(expected),
                "{} seed={seed} i={i} {request:?}",
                B::ID
            );
        }
        assert_eq!(db.into_values(), cells, "{} seed={seed}", B::ID);
    }
}

#[test]
fn c09_batch_model() {
    backends::for_backends!(B => batch_model::<B>());
}

fn batch_rollback<B: Backend>() {
    use batches::{Op::*, Request};
    let policy = Policy::max_attempts(3).unwrap();
    let update = Request {
        op: Write16,
        start: 0,
        salt: 0,
        limit: 65520,
    };
    let mut overflow = [0u32; 16];
    overflow[15] = u32::MAX;
    // The last addition overflows after fifteen buffered writes. Reuse the
    // same context on a shorter prefix, leaving the last cell untouched.
    for (mut cells, request, budget, reason) in [
        (overflow, update, batch::write16::K, Error::Arithmetic),
        ([1; 16], update, batch::write16::K - 1, Error::Budget),
        (
            [1; 16],
            Request {
                limit: 15,
                ..update
            },
            batch::write16::K,
            Error::Aborted(1),
        ),
    ] {
        let db = batch::Stm::<B>::with_layout(batch::Layout::fixed(cells)).unwrap();
        let mut cx = batch::Context::new();
        assert_eq!(
            request.run(&db, &mut cx, policy.with_instruction_budget(budget)),
            once(Err(reason))
        );
        let reuse = Request {
            op: Base8,
            ..update
        };
        assert_eq!(
            reuse.run(&db, &mut cx, policy),
            once(reuse.apply(&mut cells))
        );
        assert_eq!(db.into_values(), cells, "{}", B::ID);
    }
}

#[test]
fn batch_private_writes_are_discarded_before_reuse() {
    backends::for_backends!(B => batch_rollback::<B>());
}

#[cfg(feature = "ss-stm")]
#[test]
fn ss_stm_batch_and_dynamic_reads() {
    fn check<B: Backend>() {
        batch_cases::<B>();
        batch_model::<B>();
        batch_rollback::<B>();
        rollback::<B>();
    }
    check::<stm_backends::SsStm>();
    check::<stm_backends::SsStmLate>();
}

#[cfg(feature = "ss-stm")]
#[test]
fn ss_stm_bound_aliases_use_one_log_entry_per_distinct_cell() {
    use stm_backends::SsStm;
    // The first five arguments include aliases. Later reads extend the
    // snapshot, and multiple writes to one cell all use its original value.
    let mut cells = std::array::from_fn::<u32, 321, _>(|i| i as u32);
    let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed(cells)).unwrap();
    let policy = Policy::max_attempts(1).unwrap();
    let mut cx = batch::Context::<SsStm, 5, 5>::new();
    let mut extra_read = batch::Context::<SsStm, 6, 5>::new();
    for distinct in [6, 5, 1, 4, 6, 5] {
        // All slots collide in a low-six-bit membership filter.
        let slots = [4, 1, 4, 0, 1, 3, 2, 5, 1, 3, 1, 0, 4, 2, 2, 0].map(|i| (i % distinct) * 64);
        let at = |i: usize| db.values().at(slots[i]).unwrap();
        let bind = || {
            batch::write16::bind(
                &db,
                at(0),
                at(1),
                at(2),
                at(3),
                at(4),
                at(5),
                at(6),
                at(7),
                at(8),
                at(9),
                at(10),
                at(11),
                at(12),
                at(13),
                at(14),
                at(15),
                7,
                65520,
            )
            .unwrap()
        };
        if distinct == 6 {
            assert_eq!(bind().run(&mut cx, policy), once(Err(Error::ReadFull)));
            assert_eq!(
                bind().run(&mut extra_read, policy),
                once(Err(Error::WriteFull))
            );
            continue;
        }
        for use_tight_capacity in [true, false] {
            let before = cells;
            let x = (7 + slots.iter().map(|&slot| before[slot]).sum::<u32>()) % 65521;
            let result = if use_tight_capacity {
                bind().run(&mut cx, policy)
            } else {
                bind().run(&mut extra_read, policy)
            };
            assert_eq!(result, once(Ok(x)));
            for slot in slots {
                cells[slot] = before[slot] + 1 + (x & 1);
            }
        }
    }
    assert_eq!(db.into_values(), cells);
}

fn reuse<B: Backend, const R: usize, const W: usize>(
    seed: u32,
    count: u32,
    budget: u32,
    fault: Error,
) {
    use long::*;
    let db = Stm::<B>::with_layout(Layout::fixed([0u32; 4])).unwrap();
    let mut cx = Context::<B, R, W>::new();
    let mut call = |seed, count, budget| {
        add::bind(&db, db.values().slice(0).unwrap(), seed, count)
            .unwrap()
            .run(
                &mut cx,
                Policy::max_attempts(2)
                    .unwrap()
                    .with_instruction_budget(budget),
            )
    };
    assert_eq!(call(seed, count, budget), once(Err(fault)));
    // Observe the original first cell, then commit a fresh increment.
    assert_eq!(call(0, 1, add::K), once(Ok(1)));
    assert_eq!(db.into_values(), [1, 0, 0, 0]);
}

fn rollback<B: Backend>() {
    use long::*;
    assert_eq!((sum::READ_BOUND, sum::WRITE_BOUND), (4, 0));
    assert_eq!((add::READ_BOUND, add::WRITE_BOUND), (4, 4));
    assert_eq!((nested::READ_BOUND, nested::WRITE_BOUND), (5, 5));
    reuse::<B, 3, 4>(0, 64, add::K, Error::ReadFull);
    reuse::<B, 4, 3>(0, 64, add::K, Error::WriteFull);
    reuse::<B, 4, 4>(0, 65, add::K, Error::OutOfBounds);
    reuse::<B, 4, 4>(0, 64, add::K - 1, Error::Budget);
    for (completed, sum) in [(0, 0), (32, 144), (63, 528)] {
        // One copy, the dynamic bound check, nine operations per iteration.
        let last = 2 + 9 * (completed + 1);
        reuse::<B, 4, 4>(u32::MAX - sum, 64, last - 1, Error::Budget);
        reuse::<B, 4, 4>(u32::MAX - sum, 64, last, Error::Arithmetic);
    }
    let db = Stm::<B>::with_layout(Layout::fixed([3u32, 4, 5, 6, 7])).unwrap();
    let mut cx = Context::<B, 5, 5>::new();
    let mut call = |cols| {
        nested::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().at(4).unwrap(),
            3,
            cols,
            1,
        )
        .unwrap()
        .run(&mut cx, Policy::max_attempts(1).unwrap())
    };
    assert_eq!(call(5), once(Err(Error::OutOfBounds)));
    let report = sum::bind(&db, db.values().slice(1).unwrap(), 4, 4)
        .unwrap()
        .run(&mut cx, Policy::max_attempts(1).unwrap());
    assert_eq!(report, once(Ok(22)));
    assert_eq!(db.into_values(), [3, 4, 5, 6, 7]);
}

#[test]
fn partial_writes_never_escape() {
    backends::for_backends!(B => rollback::<B>());
}

fn sequential<B: Backend>() {
    use long::*;
    let policy = Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    for seed in 1u32..=100 {
        let mut cells = [seed, seed + 1, seed + 2, seed + 3, 0];
        let db = Stm::<B>::with_layout(Layout::fixed(cells)).unwrap();
        let mut cx = Context::<B, 5, 5>::new();
        let mut state = seed;
        for request in 0..1_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let array = db.values().slice(0).unwrap();
            let last = db.values().at(4).unwrap();
            let (report, expected) = match state % 4 {
                0 => {
                    let count = (state >> 2) % 66;
                    let width = (state >> 9) % 6;
                    let result = if count > 64 || width > 4 && count > 4 {
                        Err(Error::OutOfBounds)
                    } else if width == 0 && count > 0 {
                        Err(Error::Arithmetic)
                    } else {
                        Ok((0..count).map(|j| cells[(j % width) as usize]).sum())
                    };
                    (
                        sum::bind(&db, array, count, width)
                            .unwrap()
                            .run(&mut cx, policy),
                        result,
                    )
                }
                1 => {
                    let count = (state >> 2) % 66;
                    let result = if count > 64 {
                        Err(Error::OutOfBounds)
                    } else {
                        let mut total = seed;
                        for j in 0..count {
                            let cell = &mut cells[(j % 4) as usize];
                            *cell += 1;
                            total += *cell;
                        }
                        Ok(total)
                    };
                    (
                        add::bind(&db, array, seed, count)
                            .unwrap()
                            .run(&mut cx, policy),
                        result,
                    )
                }
                2 => {
                    let (rows, columns, stop) =
                        ((state >> 2) % 6, (state >> 6) % 6, (state >> 10) % 5);
                    let result = if rows > 4 || rows != 0 && columns > 4 {
                        Err(Error::OutOfBounds)
                    } else {
                        let mut total = 0;
                        cells[4] = 0;
                        for i in 0..rows {
                            for j in 0..columns {
                                let slot = &mut cells[j as usize];
                                *slot += i + 1;
                                if j == stop {
                                    break;
                                }
                                total += *slot - 1;
                            }
                            cells[4] += total;
                            total += 1;
                        }
                        Ok(total)
                    };
                    (
                        nested::bind(&db, array, last, rows, columns, stop)
                            .unwrap()
                            .run(&mut cx, policy),
                        result,
                    )
                }
                _ => {
                    let salt = state % 65521;
                    let mix = |v: u32| (v ^ (v >> 3)) % 65536;
                    let mut x = seed;
                    for i in 0..33 {
                        let a = mix(2 * x);
                        x = (a ^ mix(a + salt)) + i;
                    }
                    cells[4] = x;
                    (
                        combine::bind(&db, last, seed, salt)
                            .unwrap()
                            .run(&mut cx, policy),
                        Ok(x),
                    )
                }
            };
            assert_eq!(
                report,
                once(expected),
                "{} seed={seed} request={request}",
                B::ID
            );
        }
        assert_eq!(db.into_values(), cells, "{} seed={seed}", B::ID);
    }
}

#[test]
fn c09_independent_array_model() {
    backends::for_backends!(B => sequential::<B>());
}
