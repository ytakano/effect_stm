//! C09 for typed pools. Rebuild the entire physical image, including dead
//! payloads, and independently walk the live chain in logical order.
use super::*;
use crate::pool_oracle::{Allocator, Scheme, Strategy, for_managers};
use stm_workloads::chains::{Context, Reading, Stm, cycle, exchange, install, peek, pop, prepend};

use super::fixture::{Fixture, from_snapshot};

const ZERO: Reading = Reading { id: 0, value: 0 };

fn sample(rng: &mut Samples) -> Reading {
    Reading {
        id: rng.next(),
        value: rng.next(),
    }
}

fn guarded<const N: usize>(mut cells: [u32; N]) -> [u32; N] {
    cells[0] = 0x1234_5678;
    cells[N - 1] = 0xfedc_ba98;
    cells
}

fn check_counts(counts: &[[usize; 2]], seed: u64) {
    for &[errors, successes] in counts {
        assert_eq!(errors + successes, 1000);
        assert!(errors > 0 && successes > 4, "seed={seed} counts={counts:?}");
    }
}

#[derive(Clone, Copy, Debug)]
enum Request {
    Install(Reading),
    Peek(bool),
    Exchange(Reading, u32),
    Cycle(u32),
}

struct Slot {
    nodes: Allocator<1, 2>,
    live: bool,
    value: Reading,
}

impl Slot {
    fn cells(&self) -> [u32; 10] {
        let root = if self.live { self.nodes.code(0) } else { 0 };
        guarded(
            self.nodes
                .payload_cells(1, root, 0, &[[self.value.id, self.value.value]]),
        )
    }

    fn apply(&mut self, request: Request) -> Result<Reading, Error> {
        use Request::*;
        match request {
            Install(x) => {
                self.nodes.allocate(0)?;
                self.live = true;
                self.value = x;
                Ok(ZERO)
            }
            Peek(_) => self.live.then_some(self.value).ok_or(Error::WouldBlock),
            _ if !self.live => Err(Error::InvalidRef),
            Exchange(x, mode) => {
                match mode {
                    0 => self.value = x,
                    1 => self.value.value = x.value,
                    2 | 3 => return Err(Error::InvalidRef),
                    4 => return Err(Error::Aborted(7)),
                    _ => unreachable!(),
                }
                Ok(self.value)
            }
            Cycle(0) => {
                self.nodes.release(0);
                self.nodes.allocate(0).unwrap();
                self.value = ZERO;
                Ok(ZERO)
            }
            Cycle(1..=4) => Err(Error::InvalidRef),
            Cycle(5) => Err(Error::WouldBlock),
            Cycle(6) => Err(Error::Aborted(7)),
            Cycle(7) => {
                self.live = false;
                self.nodes.release(0);
                Ok(self.value)
            }
            _ => unreachable!(),
        }
    }
}

fn one<B: Backend>() -> Result<(), Error> {
    use Request::*;
    let policy = Policy::max_attempts(3)?;
    for_managers!(1, |M| {
        let initial = Stm::<B, 10>::with_typed_pool::<1, 2, Reading, M>(1)?.into_values();
        assert_eq!(
            initial,
            Allocator::<1, 2>::new(M::SCHEME).payload_cells(1, 0, 0, &[[0; 2]])
        );
        for seed in 1..=100 {
            let mut rng = Samples(seed);
            let db = from_snapshot(guarded(initial), || {
                Stm::<Fixture<Inspect<B>>, 10>::with_typed_pool::<1, 2, Reading, M>(1)
            })?;
            let mut cx = Context::<_, 8, 8>::new();
            let mut model = Slot {
                nodes: Allocator::new(M::SCHEME),
                live: false,
                value: ZERO,
            };
            let mut counts = [[0; 2]; 4];
            let mut exchanges = [false; 5];
            let mut cycles = [false; 8];
            for i in 0..1000 {
                let mut batch = [
                    Install(sample(&mut rng)),
                    Peek(rng.next().is_multiple_of(2)),
                    Exchange(sample(&mut rng), rng.next() % 5),
                    Cycle(rng.next() % 8),
                ];
                for j in 0..3 {
                    batch.swap(j, j + rng.next() as usize % (4 - j));
                }
                for request in batch {
                    let pool = db.pool_for_worker(rng.next() as usize)?;
                    let (kind, actual) = match request {
                        Install(x) => (0, install::bind(&db, pool, x)?.run(&mut cx, policy)),
                        Peek(split) => (1, peek::bind(&db, pool, split)?.run(&mut cx, policy)),
                        Exchange(x, m) => {
                            exchanges[m as usize] |= model.live;
                            (2, exchange::bind(&db, pool, x, m)?.run(&mut cx, policy))
                        }
                        Cycle(m) => {
                            cycles[m as usize] |= model.live;
                            (3, cycle::bind(&db, pool, m)?.run(&mut cx, policy))
                        }
                    };
                    counts[kind][usize::from(actual.result.is_ok())] += 1;
                    assert_eq!(
                        actual,
                        single(model.apply(request)),
                        "{} {:?} seed={seed} i={i} {request:?}",
                        B::ID,
                        M::SCHEME
                    );
                    let cells = Inspect::<B>::snapshot::<10>();
                    assert_eq!(
                        cells,
                        model.cells(),
                        "{} {:?} seed={seed} i={i} {request:?}",
                        B::ID,
                        M::SCHEME
                    );
                    model.nodes.audit_payload::<2>(&cells, 1);
                }
            }
            assert_eq!(exchanges, [true; 5]);
            assert_eq!(cycles, [true; 8]);
            check_counts(&counts, seed);
            assert_eq!(db.into_values(), model.cells());
        }
    });
    Ok(())
}

struct Chain {
    nodes: Allocator<4, 1>,
    order: Vec<(usize, Reading)>,
    words: [[u32; 2]; 4],
}

impl Chain {
    fn root(&self) -> u32 {
        self.order.last().map_or(0, |&(id, _)| self.nodes.code(id))
    }

    fn push(&mut self, worker: usize, x: Reading) -> Result<u32, Error> {
        let id = self.nodes.allocate(worker)?;
        self.nodes.links[id][0] = self.root();
        self.order.push((id, x));
        self.words[id] = [x.id, x.value];
        Ok(1)
    }

    fn pop(&mut self) -> Result<Reading, Error> {
        let (id, x) = self.order.pop().ok_or(Error::WouldBlock)?;
        self.nodes.release(id);
        Ok(x)
    }

    fn cells(&self) -> [u32; 24] {
        guarded(self.nodes.payload_cells(1, self.root(), 0, &self.words))
    }

    fn check_order(&self, cells: &[u32]) {
        let mut code = cells[1];
        for &(_, x) in self.order.iter().rev() {
            let start = 3 + 4 * ((code as usize & 7) - 1);
            assert_eq!(cells[start + 1..start + 3], [x.id, x.value]);
            code = cells[start + 3];
        }
        assert_eq!(code, 0);
    }
}

fn four<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    for_managers!(4, |M| {
        let initial = Stm::<B, 24>::with_typed_pool::<4, 1, Reading, M>(1)?.into_values();
        assert_eq!(
            initial,
            Allocator::<4, 1>::new(M::SCHEME).payload_cells(1, 0, 0, &[[0; 2]; 4])
        );
        for seed in 1..=100 {
            let mut rng = Samples(seed);
            let db = from_snapshot(guarded(initial), || {
                Stm::<Fixture<Inspect<B>>, 24>::with_typed_pool::<4, 1, Reading, M>(1)
            })?;
            let mut cx = Context::<_, 22, 22>::new();
            let mut model = Chain {
                nodes: Allocator::new(M::SCHEME),
                order: Vec::with_capacity(4),
                words: [[0; 2]; 4],
            };
            let mut counts = [[0; 2]; 2];
            let mut pushes = 1000;
            for i in 0..2000 {
                let push = rng.next() % (2000 - i) < pushes;
                let worker = rng.next() as usize;
                let pool = db.pool_for_worker(worker)?;
                let ok = if push {
                    pushes -= 1;
                    let x = sample(&mut rng);
                    let actual = prepend::bind(&db, pool, x)?.run(&mut cx, policy);
                    assert_eq!(
                        actual,
                        single(model.push(worker, x)),
                        "{} {:?} seed={seed} i={i}",
                        B::ID,
                        M::SCHEME
                    );
                    actual.result.is_ok()
                } else {
                    let actual = pop::bind(&db, pool)?.run(&mut cx, policy);
                    assert_eq!(
                        actual,
                        single(model.pop()),
                        "{} {:?} seed={seed} i={i}",
                        B::ID,
                        M::SCHEME
                    );
                    actual.result.is_ok()
                };
                counts[usize::from(push)][usize::from(ok)] += 1;
                let cells = Inspect::<B>::snapshot::<24>();
                assert_eq!(
                    cells,
                    model.cells(),
                    "{} {:?} seed={seed} i={i}",
                    B::ID,
                    M::SCHEME
                );
                model.nodes.audit_payload::<2>(&cells, 1);
                model.check_order(&cells);
            }
            check_counts(&counts, seed);
            assert_eq!(db.into_values(), model.cells());
        }
    });
    Ok(())
}

#[test]
fn c09_typed_slot() -> Result<(), Error> {
    one::<GlobalLock>()?;
    one::<Tl2>()?;
    one::<Norec>()
}

#[test]
fn c09_typed_chain() -> Result<(), Error> {
    four::<GlobalLock>()?;
    four::<Tl2>()?;
    four::<Norec>()
}

fn reservations<B: Backend>() -> Result<(), Error> {
    let invalid = Some(Error::OutOfBounds);
    for_managers!(4, |M| {
        let end = 3
            + 18
            + match M::SCHEME {
                Scheme::Workers(n) => n,
                _ => 1,
            };
        let db = Stm::<B, 28>::with_typed_pool::<4, 1, Reading, M>(3)?;
        for i in 3..end {
            assert_eq!(db.tvar(i).err(), invalid);
        }
        for start in 1..end {
            assert_eq!(db.array::<3>(start).err(), invalid);
            assert_eq!(db.arena::<1, 1>(start).err(), invalid);
        }
        assert_eq!(db.array::<28>(0).err(), invalid);
        for start in [0, end] {
            db.array::<3>(start)?;
            db.arena::<1, 1>(start)?;
            for i in start..start + 3 {
                db.tvar(i)?;
            }
        }
        let other = Stm::<B, 28>::with_typed_pool::<4, 1, Reading, M>(3)?;
        assert_eq!(
            prepend::bind(&db, other.pool_for_worker(0)?, ZERO).err(),
            Some(Error::ForeignStore)
        );
        assert_eq!(other.into_values(), db.into_values());
        let size = end - 3;
        Stm::<B, 28>::with_typed_pool::<4, 1, Reading, M>(28 - size)?;
        for base in [29 - size, usize::MAX - size + 1, usize::MAX] {
            assert_eq!(
                Stm::<B, 28>::with_typed_pool::<4, 1, Reading, M>(base).err(),
                invalid
            );
        }
        assert_eq!(
            Stm::<B, 28>::with_typed_pool::<0, 1, Reading, M>(0).err(),
            invalid
        );
        assert_eq!(
            Stm::<B, 28>::with_typed_pool::<1, 0, Reading, M>(0).err(),
            invalid
        );
        assert_eq!(
            Stm::<B, 28>::with_typed_pool::<1, 3, Reading, M>(0).err(),
            invalid
        );
        assert_eq!(
            Stm::<B, 28>::with_typed_pool::<{ 1 << 31 }, 1, Reading, M>(0).err(),
            invalid
        );
    });
    assert_eq!(
        Stm::<B, 28>::with_typed_pool::<4, 1, Reading, stm::WorkerFreeList<0>>(0).err(),
        invalid
    );
    assert_eq!(
        Stm::<B, 28>::with_typed_pool::<4, 1, Reading, stm::WorkerFreeList<5>>(0).err(),
        invalid
    );
    assert_eq!(
        Stm::<B, 18>::with_typed_pool::<4, 1, Reading, stm::FreeList>(0).err(),
        invalid
    );

    let db = Stm::<Inspect<B>, 19>::with_typed_pool::<4, 1, Reading, stm::FreeList>(0)?;
    let mut initial = [0; 19];
    initial[5] = 2;
    initial[9] = 3;
    initial[13] = 4;
    initial[18] = 1;
    assert_eq!(Inspect::<B>::snapshot(), initial);
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<_, 19, 6>::new();
    let x = Reading { id: 17, value: 71 };
    let put = || prepend::bind(&db, db.pool_for_worker(0)?, x);
    let take = || pop::bind(&db, db.pool_for_worker(1)?);
    for generation in 1..=2 {
        assert_eq!(put()?.run(&mut cx, policy), single(Ok(1)));
        let mut live = initial;
        live[0] = 8 * generation + 1;
        live[2..6].copy_from_slice(&[2 * generation + 1, x.id, x.value, 0]);
        live[18] = 2;
        assert_eq!(Inspect::<B>::snapshot(), live);
        assert_eq!(take()?.run(&mut cx, policy), single(Ok(x)));
        initial[2..5].copy_from_slice(&[2 * generation, x.id, x.value]);
        assert_eq!(Inspect::<B>::snapshot(), initial);
    }
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn workers<B: Backend>() -> Result<(), Error> {
    let db = Stm::<Inspect<B>, 22>::with_typed_pool::<4, 1, Reading, stm::WorkerFreeList<4>>(0)?;
    let policy = Policy::max_attempts(3)?;
    let mut cx = Context::<_, 22, 6>::new();
    let x = Reading {
        id: 123,
        value: u32::MAX,
    };
    let put = || prepend::bind(&db, db.pool_for_worker(usize::MAX)?, x);
    for id in [4, 1, 2, 3] {
        assert_eq!(put()?.run(&mut cx, policy), single(Ok(1)));
        assert_eq!(Inspect::<B>::snapshot::<22>()[0], 8 + id);
    }
    let full = Inspect::<B>::snapshot::<22>();
    assert_eq!(put()?.run(&mut cx, policy), single(Err(Error::WouldBlock)));
    assert_eq!(Inspect::<B>::snapshot(), full);
    let take = pop::bind(&db, db.pool_for_worker(0)?)?;
    assert_eq!(take.run(&mut cx, policy), single(Ok(x)));
    assert_eq!(Inspect::<B>::snapshot::<22>()[18..], [0, 0, 3, 0]);
    assert_eq!(put()?.run(&mut cx, policy), single(Ok(1)));
    let mut renewed = full;
    renewed[0] = 19;
    renewed[10] = 5;
    assert_eq!(db.into_values(), renewed);
    Ok(())
}

#[test]
fn typed_pool_reservation_and_worker_wraparound() -> Result<(), Error> {
    reservations::<GlobalLock>()?;
    reservations::<Tl2>()?;
    reservations::<Norec>()?;
    workers::<GlobalLock>()?;
    workers::<Tl2>()?;
    workers::<Norec>()
}

#[test]
fn typed_pool_size_checks_precede_initialization() {
    for_managers!(4, |M| {
        type Pool = stm::TypedPool<4, 1, Reading, M>;
        let original = [u32::MAX; 24];
        let mut cells = original;
        let max = usize::MAX;
        for width in [0, max, max - 1, max / 4, max / 4 - 2] {
            assert_eq!(
                Pool::initialize_with_cells(&mut cells, 1, width).err(),
                Some(Error::OutOfBounds)
            );
            assert_eq!(cells, original);
        }
        let mut expected =
            Allocator::<4, 1>::new(M::SCHEME).payload_cells::<24, 2>(1, 0, 0, &[[0; 2]; 4]);
        let end = if matches!(M::SCHEME, Scheme::Workers(4)) {
            23
        } else {
            20
        };
        expected[0] = u32::MAX;
        expected[end..].fill(u32::MAX);
        Pool::initialize_with_cells(&mut cells, 1, 2).unwrap();
        assert_eq!(cells, expected);
    });
}
