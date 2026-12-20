//! C09 for whole and projected accesses to multiword records.
use super::fixture::{Fixture, from_snapshot};
use super::*;
use crate::pool_oracle::{Strategy, for_managers};
use crate::sample_oracle::{Pair, Record, Request, Slot, Stack, sample_words};
use stm_workloads::samples::{
    Context, Packet, Sample, Stm, assign, fetch, inspect, publish, push_packet, recycle,
    revise_packet, start, take_packet,
};

fn flag(rng: &mut Samples) -> bool {
    rng.next().is_multiple_of(2)
}

fn index(rng: &mut Samples) -> u32 {
    match rng.next() % 8 {
        6 => 2,
        7 => u32::MAX,
        n => n % 2,
    }
}

fn wide(rng: &mut Samples) -> u64 {
    match rng.next() % 16 {
        0 => 0,
        1 => 1,
        2 => u64::MAX,
        3 => i64::MIN as u64,
        4 => i64::MAX as u64,
        5 => u32::MAX.into(),
        6 => 1 << 32,
        7 => 4_294_967_298,
        8 => rng.next().into(),
        9 => u64::from(rng.next()) << 32,
        _ => u64::from(rng.next()) << 32 | u64::from(rng.next()),
    }
}

fn pair(rng: &mut Samples) -> Pair {
    (flag(rng), wide(rng))
}

fn sample((valid, count): Pair) -> Sample {
    Sample { valid, count }
}

fn record(rng: &mut Samples) -> Record {
    Record {
        active: flag(rng),
        offset: match rng.next() % 8 {
            0 => i32::MIN,
            1 => i32::MAX,
            2 => -1,
            3 => 0,
            4 => 1,
            _ => rng.next() as i32,
        },
        tag: rng.next(),
        total: wide(rng) as i64,
        done: flag(rng),
        count: wide(rng),
    }
}

fn packet(x: Record) -> Packet {
    Packet {
        active: x.active,
        offset: x.offset,
        tag: x.tag,
        total: x.total,
        done: x.done,
        count: x.count,
    }
}

fn sample_cells(values: [Pair; 2]) -> [u32; 9] {
    let [[a, b, c], [d, e, f]] = values.map(sample_words);
    [0, a, b, c, 0, d, e, f, 0]
}

fn arena<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    for seed in 1..=100 {
        let mut rng = Samples(seed);
        let db = Stm::<Inspect<B>, 9>::with_typed_arena::<2, 1, Sample>(0)?;
        let mut cx = Context::<_, 9, 9>::new();
        let mut values = [Pair::default(); 2];
        assert_eq!(Inspect::<B>::snapshot(), sample_cells(values));
        for i in 0..1000 {
            let j = index(&mut rng);
            let x = pair(&mut rng);
            let split = flag(&mut rng);
            let stop = rng.next().is_multiple_of(4);
            let actual = assign::bind(&db, db.typed_arena()?, j, sample(x), split, stop)?
                .run(&mut cx, policy);
            let expected = match values.get_mut(j as usize) {
                None => Err(Error::OutOfBounds),
                Some(_) if stop => Err(Error::Aborted(7)),
                Some(dest) => Ok(sample(std::mem::replace(dest, x))),
            };
            assert_eq!(
                (actual, Inspect::<B>::snapshot()),
                (single(expected), sample_cells(values)),
                "{} seed={seed} i={i} assign({j}, {x:?}, {split}, {stop})",
                B::ID
            );

            let j = index(&mut rng);
            let split = flag(&mut rng);
            let actual = fetch::bind(&db, db.typed_arena()?, j, split)?.run(&mut cx, policy);
            let expected = values
                .get(j as usize)
                .copied()
                .map(sample)
                .ok_or(Error::OutOfBounds);
            assert_eq!(
                (actual, Inspect::<B>::snapshot()),
                (single(expected), sample_cells(values)),
                "{} seed={seed} i={i} fetch({j}, {split})",
                B::ID
            );
        }
        assert_eq!(db.into_values(), sample_cells(values));
    }
    Ok(())
}

fn packet_arena<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    for seed in 1..=100 {
        let mut rng = Samples(seed);
        let db = Stm::<Inspect<B>, 21>::with_typed_arena::<2, 2, Packet>(0)?;
        let mut cx = Context::<_, 21, 21>::new();
        let mut values = [Record::default(); 2];
        let mut cells = [0; 21];
        assert_eq!(Inspect::<B>::snapshot(), cells);
        for i in 0..1000 {
            let j = index(&mut rng);
            let x = record(&mut rng);
            let split = flag(&mut rng);
            let actual = revise_packet::bind(&db, db.typed_arena()?, j, packet(x), split)?
                .run(&mut cx, policy);
            let expected = values
                .get_mut(j as usize)
                .ok_or(Error::OutOfBounds)
                .map(|dest| {
                    let start = 1 + 10 * j as usize;
                    cells[0] = j + 1;
                    cells[start..start + 8].copy_from_slice(&x.words());
                    cells[start + 9] = j + 1;
                    packet(std::mem::replace(dest, x))
                });
            assert_eq!(
                (actual, Inspect::<B>::snapshot()),
                (single(expected), cells),
                "{} seed={seed} i={i} revise_packet({j}, {x:?}, {split})",
                B::ID
            );
        }
        assert_eq!(db.into_values(), cells);
    }
    Ok(())
}

fn check_counts(counts: &[[usize; 2]], seed: u64) {
    for &[errors, successes] in counts {
        assert_eq!(errors + successes, 1000);
        assert!(errors > 0 && successes > 2, "seed={seed} counts={counts:?}");
    }
}

fn slot<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    for_managers!(1, |M| {
        for seed in 1..=100 {
            let mut rng = Samples(seed);
            let db = Stm::<Inspect<B>, 9>::with_typed_pool::<1, 2, Sample, M>(0)?;
            let mut cx = Context::<_, 9, 9>::new();
            let mut model = Slot::new(M::SCHEME);
            // Each node pops one reference and pushes two, so reserve 1 + L.
            let mut todo = Vec::with_capacity(1 + 1);
            let mut counts = [[0; 2]; 4];
            let mut reads = [false; 2];
            let mut modes = [false; 4];
            let mut recycled = [false; 2];
            assert_eq!(Inspect::<B>::snapshot(), model.cells());
            for i in 0..1000 {
                let mut batch = [
                    Request::Start(pair(&mut rng)),
                    Request::Inspect(flag(&mut rng)),
                    Request::Publish(pair(&mut rng), rng.next() % 4),
                    Request::Recycle(flag(&mut rng)),
                ];
                for j in 0..3 {
                    batch.swap(j, j + rng.next() as usize % (4 - j));
                }
                for request in batch {
                    let pool = db.pool_for_worker(rng.next() as usize)?;
                    let (kind, actual) = match request {
                        Request::Start(x) => {
                            (0, start::bind(&db, pool, sample(x))?.run(&mut cx, policy))
                        }
                        Request::Inspect(split) => {
                            reads[usize::from(split)] |= model.live;
                            (1, inspect::bind(&db, pool, split)?.run(&mut cx, policy))
                        }
                        Request::Publish(x, mode) => {
                            modes[mode as usize] |= model.live;
                            (
                                2,
                                publish::bind(&db, pool, sample(x), mode)?.run(&mut cx, policy),
                            )
                        }
                        Request::Recycle(remove) => {
                            recycled[usize::from(remove)] |= model.live;
                            (3, recycle::bind(&db, pool, remove)?.run(&mut cx, policy))
                        }
                    };
                    counts[kind][usize::from(actual.result.is_ok())] += 1;
                    let expected = model.apply(request).map(sample);
                    let cells = Inspect::<B>::snapshot();
                    assert_eq!(
                        (actual, cells),
                        (single(expected), model.cells()),
                        "{} {:?} seed={seed} i={i} {request:?}",
                        B::ID,
                        M::SCHEME
                    );
                    model.audit(&cells, &mut todo);
                }
            }
            assert_eq!(reads, [true; 2]);
            assert_eq!(modes, [true; 4]);
            assert_eq!(recycled, [true; 2]);
            check_counts(&counts, seed);
            assert_eq!(db.into_values(), model.cells());
        }
    });
    Ok(())
}

fn stack<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    for_managers!(2, |M| {
        let mut initial = Stm::<B, 26>::with_typed_pool::<2, 2, Packet, M>(0)?.into_values();
        let empty = Stack::new(M::SCHEME);
        if let Some(sentinel) = empty.sentinel {
            assert_eq!(initial[25], 0);
            initial[25] = sentinel;
        }
        assert_eq!(initial, empty.cells());
        for seed in 1..=100 {
            let mut rng = Samples(seed);
            let db = from_snapshot(initial, || {
                Stm::<Fixture<Inspect<B>>, 26>::with_typed_pool::<2, 2, Packet, M>(0)
            })?;
            assert_eq!(db.tvar(25).is_ok(), empty.sentinel.is_some());
            let mut cx = Context::<_, 26, 26>::new();
            let mut model = Stack::new(M::SCHEME);
            // Each node pops one reference and pushes two, so reserve 1 + L.
            let mut todo = Vec::with_capacity(1 + 2);
            let mut counts = [[0; 2]; 2];
            let mut pushes = 1000;
            for i in 0..2000 {
                let push = rng.next() % (2000 - i) < pushes;
                let worker = rng.next() as usize;
                let pool = db.pool_for_worker(worker)?;
                let (actual, expected) = if push {
                    pushes -= 1;
                    let x = record(&mut rng);
                    (
                        push_packet::bind(&db, pool, packet(x))?.run(&mut cx, policy),
                        model.push(worker, x),
                    )
                } else {
                    (
                        take_packet::bind(&db, pool)?.run(&mut cx, policy),
                        model.take(),
                    )
                };
                counts[usize::from(push)][usize::from(actual.result.is_ok())] += 1;
                let cells = Inspect::<B>::snapshot();
                assert_eq!(
                    (actual, cells),
                    (single(expected.map(packet)), model.cells()),
                    "{} {:?} seed={seed} i={i} worker={worker} push={push}",
                    B::ID,
                    M::SCHEME
                );
                model.audit(&cells, &mut todo);
            }
            check_counts(&counts, seed);
            assert_eq!(db.into_values(), model.cells());
        }
    });
    Ok(())
}

#[test]
fn c09_sample_arena() -> Result<(), Error> {
    arena::<GlobalLock>()?;
    arena::<Tl2>()?;
    arena::<Norec>()
}

#[test]
fn c09_packet_arena() -> Result<(), Error> {
    packet_arena::<GlobalLock>()?;
    packet_arena::<Tl2>()?;
    packet_arena::<Norec>()
}

#[test]
fn c09_sample_pool() -> Result<(), Error> {
    slot::<GlobalLock>()?;
    slot::<Tl2>()?;
    slot::<Norec>()
}

#[test]
fn c09_packet_pool() -> Result<(), Error> {
    stack::<GlobalLock>()?;
    stack::<Tl2>()?;
    stack::<Norec>()
}

include!("../support/word_failures.rs");

type Observed<B> = Fixture<Inspect<B>>;

fn adjustments<B: Backend, P: stm::Reservation>(
    mut initial: [u32; 9],
    valid: usize,
    create: impl Fn() -> Result<word_failures::Stm<Observed<B>, 9, P>, Error>,
    run: impl Fn(
        &word_failures::Stm<Observed<B>, 9, P>,
        &mut word_failures::Context<Observed<B>, 9, 9>,
        Policy,
        u64,
        bool,
    ) -> Result<Report<u64>, Error>,
) -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    for seed in 1..=100 {
        let mut rng = Samples(seed);
        initial[valid] = [0, 1, 2, u32::MAX][seed as usize % 4];
        let db = from_snapshot(initial, &create)?;
        let mut cx = word_failures::Context::new();
        let mut cells = initial;
        for i in 0..1000 {
            // Check validation before overflow, rollback of a tentative repair,
            // then successful repair and ordinary writes on the same context.
            let (n, repair) = match i {
                0 => (u64::MAX, false),
                1 => (u64::MAX, true),
                2 => (0, false),
                3 => (0x1234_5678_abcd_ef01, true),
                4 => (u64::MAX - 1, false),
                _ => (wide(&mut rng), flag(&mut rng)),
            };
            let code = if repair { 1 } else { cells[valid] };
            let expected = if code > 1 {
                Err(Error::OutOfBounds)
            } else if n == u64::MAX {
                Err(Error::Arithmetic)
            } else {
                cells[valid..valid + 3].copy_from_slice(&sample_words((code == 1, n)));
                Ok(n + 1)
            };
            let actual = run(&db, &mut cx, policy, n, repair)?;
            assert_eq!(
                (actual, Inspect::<B>::snapshot()),
                (single(expected), cells),
                "{} {} seed={seed} i={i} n={n} repair={repair}",
                B::ID,
                std::any::type_name::<P>()
            );
        }
        assert_eq!(db.into_values(), cells);
    }
    Ok(())
}

fn adjust_cases<B: Backend>() -> Result<(), Error> {
    use word_failures::{Sample, Stm, adjust_arena, adjust_pool};
    adjustments::<B, _>(
        [2, 0, 17, 35, 2, 1, 51, 68, 1],
        1,
        || Stm::<Observed<B>, 9>::with_typed_arena::<2, 1, Sample>(0),
        |db, cx, policy, n, repair| {
            Ok(adjust_arena::bind(db, db.typed_arena()?, n, repair)?.run(cx, policy))
        },
    )?;
    for_managers!(1, |M| {
        // The only slot is live at generation one. All managers are empty.
        adjustments::<B, _>(
            [3, 0, 3, 0, 17, 35, 0, 0, 0],
            3,
            || Stm::<Observed<B>, 9>::with_typed_pool::<1, 2, Sample, M>(0),
            |db, cx, policy, n, repair| {
                Ok(adjust_pool::bind(db, db.pool_for_worker(0)?, n, repair)?.run(cx, policy))
            },
        )?;
    });
    Ok(())
}

#[test]
fn c09_adjust_arena_and_pool() -> Result<(), Error> {
    adjust_cases::<GlobalLock>()?;
    adjust_cases::<Tl2>()?;
    adjust_cases::<Norec>()
}
