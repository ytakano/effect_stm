use super::*;
use stm::Fault;
use stm_workloads::readings::{
    Context, Reading, Stm, TArena, connect, follow, observe, replace, revise,
};

const ZERO: Reading = Reading { id: 0, value: 0 };
const LEFT: u32 = 0xaabb_ccdd;
const RIGHT: u32 = 0x1234_5678;

// Supply nonzero guard cells, and optionally impossible references, without
// making reserved cells accessible to ordinary transaction handles.
struct Fixture<B, const ROOT: u32 = 0, const LINK: u32 = 0>(std::marker::PhantomData<B>);

impl<B: Backend, const ROOT: u32, const LINK: u32> Backend for Fixture<B, ROOT, LINK> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;

    fn init<const N: usize>(mut cells: [u32; N]) -> Self::Store<N> {
        assert_eq!(N, 9);
        assert_eq!(cells, [0; N]);
        cells[0] = LEFT;
        cells[1] = ROOT;
        cells[4] = LINK;
        cells[8] = RIGHT;
        B::init(cells)
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        B::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        B::scratch()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        B::begin(store, scratch)
    }
}

#[derive(Clone, Copy, Debug)]
enum Request {
    Replace(Reading),
    Observe(u32, bool),
    Revise(u32, Reading, bool),
    Connect(u32, u32),
    Follow(bool),
}

#[derive(Clone, Copy)]
struct Model {
    head: Option<usize>,
    links: [Option<usize>; 2],
    values: [Reading; 2],
}

impl Model {
    fn cells(self) -> [u32; 9] {
        let code = |index: Option<usize>| index.map_or(0, |i| i as u32 + 1);
        let [a, b] = self.values;
        [
            LEFT,
            code(self.head),
            a.id,
            a.value,
            code(self.links[0]),
            b.id,
            b.value,
            code(self.links[1]),
            RIGHT,
        ]
    }

    fn apply(&mut self, request: Request) -> Result<Reading, Error> {
        let index = |i: u32| {
            if i < 2 {
                Ok(i as usize)
            } else {
                Err(Error::OutOfBounds)
            }
        };
        let mut next = *self;
        let result = match request {
            Request::Replace(x) => std::mem::replace(&mut next.values[0], x),
            Request::Observe(i, _) => self.values[index(i)?],
            Request::Revise(i, x, stop) => {
                let dest = &mut next.values[index(i)?];
                *dest = x;
                if stop {
                    return Err(Error::Aborted(7));
                }
                let sum = u64::from(x.id) + u64::from(x.value);
                dest.value = u32::try_from(sum).map_err(|_| Error::Arithmetic)?;
                dest.id ^= 1;
                *dest
            }
            Request::Connect(i, j) => {
                let start = index(i)?;
                next.head = Some(start);
                let end = index(j)?;
                next.links[start] = Some(end);
                self.values[end]
            }
            Request::Follow(advance) => {
                let dest = self.head.and_then(|i| self.links[i]);
                if advance {
                    next.head = dest;
                }
                self.values[dest.ok_or(Error::OutOfBounds)?]
            }
        };
        *self = next;
        Ok(result)
    }
}

fn sample_index(rng: &mut Samples) -> u32 {
    match rng.next() % 8 {
        6 => 2,
        7 => u32::MAX,
        i => i % 2,
    }
}

fn sequence<B: Backend>() -> Result<(), Error> {
    let policy = Policy::max_attempts(3)?;
    for seed in 1..=100 {
        let mut rng = Samples(seed);
        let db = Stm::<Inspect<Fixture<B>>, 9>::with_typed_arena::<2, 1, Reading>(1)?;
        let mut cx = Context::<_, 4, 2>::new();
        let mut model = Model {
            head: None,
            links: [None; 2],
            values: [ZERO; 2],
        };
        assert_eq!(Inspect::<Fixture<B>>::snapshot(), model.cells());
        for i in 0..1000 {
            let x = Reading {
                id: rng.next(),
                value: rng.next(),
            };
            for request in [
                Request::Replace(x),
                Request::Revise(
                    sample_index(&mut rng),
                    Reading {
                        id: rng.next(),
                        value: rng.next(),
                    },
                    rng.next().is_multiple_of(4),
                ),
                Request::Observe(sample_index(&mut rng), rng.next().is_multiple_of(2)),
                Request::Connect(sample_index(&mut rng), sample_index(&mut rng)),
                Request::Follow(rng.next().is_multiple_of(2)),
            ] {
                let a = db.typed_arena()?;
                let actual = match request {
                    Request::Replace(x) => replace::bind(&db, a, x)?.run(&mut cx, policy),
                    Request::Revise(j, x, stop) => {
                        revise::bind(&db, a, j, x, stop)?.run(&mut cx, policy)
                    }
                    Request::Observe(j, split) => {
                        observe::bind(&db, a, j, split)?.run(&mut cx, policy)
                    }
                    Request::Connect(j, k) => connect::bind(&db, a, j, k)?.run(&mut cx, policy),
                    Request::Follow(advance) => follow::bind(&db, a, advance)?.run(&mut cx, policy),
                };
                assert_eq!(
                    actual,
                    single(model.apply(request)),
                    "{} seed={seed} i={i} {request:?}",
                    B::ID
                );
                assert_eq!(
                    Inspect::<Fixture<B>>::snapshot(),
                    model.cells(),
                    "{} seed={seed} i={i} {request:?}",
                    B::ID
                );
                if actual.result.is_err() {
                    let probe = observe::bind(&db, db.typed_arena()?, 0, false)?;
                    assert_eq!(probe.run(&mut cx, policy), single(Ok(model.values[0])));
                    assert_eq!(Inspect::<Fixture<B>>::snapshot(), model.cells());
                }
            }
        }
        assert_eq!(db.into_values(), model.cells());
    }
    Ok(())
}

#[test]
fn c09_typed_readings() -> Result<(), Error> {
    sequence::<GlobalLock>()?;
    sequence::<Tl2>()?;
    sequence::<Norec>()
}

fn geometry<B: Backend>() -> Result<(), Error> {
    let invalid = Some(Error::OutOfBounds);
    for base in [1, usize::MAX - 6, usize::MAX] {
        assert_eq!(
            Stm::<B, 7>::with_typed_arena::<2, 1, Reading>(base).err(),
            invalid
        );
    }
    assert_eq!(
        Stm::<B, 6>::with_typed_arena::<2, 1, Reading>(0).err(),
        invalid
    );
    assert_eq!(
        Stm::<B, 7>::with_typed_arena::<0, 1, Reading>(0).err(),
        invalid
    );
    assert_eq!(
        Stm::<B, 7>::with_typed_arena::<1, 0, Reading>(0).err(),
        invalid
    );
    assert_eq!(
        Stm::<B, 7>::with_typed_arena::<1, 3, Reading>(0).err(),
        invalid
    );
    assert_eq!(
        Stm::<B, 7>::with_typed_arena::<{ u32::MAX }, 2, Reading>(0).err(),
        invalid
    );
    assert_eq!(
        Stm::<B, 9>::with_typed_arena::<2, 2, Reading>(0)?.into_values(),
        [0; 9]
    );
    assert_eq!(
        Stm::<B, 8>::with_typed_arena::<2, 2, Reading>(0).err(),
        invalid
    );

    let db = Stm::<B, 13>::with_typed_arena::<2, 1, Reading>(3)?;
    for i in 3..10 {
        assert_eq!(db.tvar(i).err(), invalid);
    }
    for base in 1..10 {
        assert_eq!(db.array::<3>(base).err(), invalid);
        assert_eq!(db.arena::<1, 1>(base).err(), invalid);
    }
    assert_eq!(db.array::<13>(0).err(), invalid);
    assert_eq!(db.arena::<6, 1>(0).err(), invalid);
    for base in [0, 10] {
        db.array::<3>(base)?;
        db.arena::<1, 1>(base)?;
        for i in base..base + 3 {
            db.tvar(i)?;
        }
    }

    let other = Stm::<B, 13>::with_typed_arena::<2, 1, Reading>(3)?;
    let foreign: TArena<'_, B, 13, 2, 1, Reading> = other.typed_arena()?;
    assert_eq!(
        replace::bind(&db, foreign, ZERO).err(),
        Some(Error::ForeignStore)
    );
    assert_eq!(other.into_values(), [0; 13]);
    assert_eq!(db.into_values(), [0; 13]);

    let db: Stm<B, 7, stm::TypedArena<2, 1, Reading>> =
        Stm::<B, 7>::with_typed_arena::<2, 1, Reading>(0)?;
    let p = Policy::max_attempts(3)?;
    let mut cx = Context::<_, 4, 2>::new();
    let x = Reading { id: 9, value: 10 };
    assert_eq!(
        replace::bind(&db, db.typed_arena()?, x)?.run(&mut cx, p),
        single(Ok(ZERO))
    );
    assert_eq!(
        connect::bind(&db, db.typed_arena()?, 1, 0)?.run(&mut cx, p),
        single(Ok(x))
    );
    assert_eq!(
        follow::bind(&db, db.typed_arena()?, false)?.run(&mut cx, p),
        single(Ok(x))
    );
    assert_eq!(db.into_values(), [2, 9, 10, 0, 0, 0, 1]);
    Ok(())
}

#[test]
fn reservation_boundaries_ownership_and_reacquisition() -> Result<(), Error> {
    geometry::<GlobalLock>()?;
    geometry::<Tl2>()?;
    geometry::<Norec>()
}

fn rollback<B: Backend>() -> Result<(), Error> {
    let db = Stm::<Inspect<B>, 7>::with_typed_arena::<2, 1, Reading>(0)?;
    let p = Policy::max_attempts(3)?;
    let arena = || db.typed_arena().unwrap();
    let x = Reading { id: 11, value: 20 };
    let overflow = Reading {
        id: u32::MAX,
        value: 1,
    };
    let mut cx = Context::<_, 4, 2>::new();
    // Root is empty. After connecting 0 to 1, advancing twice would
    // tentatively clear the root before dereferencing a null link.
    assert_eq!(
        follow::bind(&db, arena(), true)?.run(&mut cx, p),
        single(Err(Error::OutOfBounds))
    );
    assert_eq!(Inspect::<B>::snapshot(), [0; 7]);
    assert_eq!(
        connect::bind(&db, arena(), 0, 1)?.run(&mut cx, p),
        single(Ok(ZERO))
    );
    assert_eq!(
        follow::bind(&db, arena(), true)?.run(&mut cx, p),
        single(Ok(ZERO))
    );
    let initial = [2, 0, 0, 2, 0, 0, 0];
    macro_rules! failure {
        ($call:expr, $policy:expr, $error:expr) => {{
            assert_eq!($call.run(&mut cx, $policy), single(Err($error)));
            assert_eq!(Inspect::<B>::snapshot(), initial);
            assert_eq!(
                replace::bind(&db, arena(), ZERO)?.run(&mut cx, p),
                single(Ok(ZERO))
            );
            assert_eq!(Inspect::<B>::snapshot(), initial);
        }};
    }
    failure!(follow::bind(&db, arena(), true)?, p, Error::OutOfBounds);
    failure!(
        connect::bind(&db, arena(), 0, u32::MAX)?,
        p,
        Error::OutOfBounds
    );
    failure!(
        revise::bind(&db, arena(), 2, overflow, true)?,
        p,
        Error::OutOfBounds
    );
    failure!(
        revise::bind(&db, arena(), 0, overflow, true)?,
        p,
        Error::Aborted(7)
    );
    failure!(
        revise::bind(&db, arena(), 0, overflow, false)?,
        p,
        Error::Arithmetic
    );
    // Only the second write and return remain after this instruction.
    failure!(
        replace::bind(&db, arena(), x)?,
        p.with_instruction_budget(replace::K - 2),
        Error::Budget
    );

    let mut write_limited = Context::<_, 2, 1>::new();
    assert_eq!(
        replace::bind(&db, arena(), x)?.run(&mut write_limited, p),
        single(Err(Error::WriteFull))
    );
    assert_eq!(Inspect::<B>::snapshot(), initial);
    assert_eq!(
        observe::bind(&db, arena(), 0, true)?.run(&mut write_limited, p),
        single(Ok(ZERO))
    );
    assert_eq!(Inspect::<B>::snapshot(), initial);

    // The two buffered pointer updates require no read slots. The second
    // component of the destination value is the first read beyond capacity.
    let mut read_limited = Context::<_, 1, 2>::new();
    assert_eq!(
        connect::bind(&db, arena(), 0, 0)?.run(&mut read_limited, p),
        single(Err(Error::ReadFull))
    );
    assert_eq!(Inspect::<B>::snapshot(), initial);
    assert_eq!(
        revise::bind(&db, arena(), 1, x, false)?.run(&mut read_limited, p),
        single(Ok(Reading { id: 10, value: 31 }))
    );
    assert_eq!(db.into_values(), [2, 0, 0, 2, 10, 31, 0]);
    Ok(())
}

fn malformed<B: Backend, const ROOT: u32, const LINK: u32>() -> Result<(), Error> {
    let db = Stm::<Inspect<Fixture<B, ROOT, LINK>>, 9>::with_typed_arena::<2, 1, Reading>(1)?;
    let p = Policy::max_attempts(3)?;
    let mut cx = Context::<_, 4, 2>::new();
    assert_eq!(
        follow::bind(&db, db.typed_arena()?, true)?.run(&mut cx, p),
        single(Err(Error::OutOfBounds))
    );
    assert_eq!(
        Inspect::<Fixture<B, ROOT, LINK>>::snapshot(),
        [LEFT, ROOT, 0, 0, LINK, 0, 0, 0, RIGHT]
    );
    assert_eq!(
        connect::bind(&db, db.typed_arena()?, 0, 1)?.run(&mut cx, p),
        single(Ok(ZERO))
    );
    assert_eq!(db.into_values(), [LEFT, 1, 0, 0, 2, 0, 0, 0, RIGHT]);
    Ok(())
}

fn failures<B: Backend>() -> Result<(), Error> {
    rollback::<B>()?;
    malformed::<B, 3, 0>()?;
    malformed::<B, { u32::MAX }, 0>()?;
    malformed::<B, 1, 3>()?;
    malformed::<B, 1, { u32::MAX }>()
}

#[test]
fn failed_components_and_invalid_references_leave_no_writes() -> Result<(), Error> {
    failures::<GlobalLock>()?;
    failures::<Tl2>()?;
    failures::<Norec>()
}

#[test]
fn reservation_size_math_rejects_wraparound() {
    // Exercise the constructor's internal size arithmetic even on a 64-bit
    // host where every DSL field count and u32 length fit when multiplied.
    type One = stm::TypedArena<1, 1, Reading>;
    type Two = stm::TypedArena<2, 1, Reading>;
    let max = usize::MAX;
    let invalid = Some(Error::OutOfBounds);
    assert_eq!(One::reserve(0, max, 0).err(), invalid);
    assert_eq!(One::reserve(0, max, max).err(), invalid);
    assert_eq!(One::reserve(0, max, max - 1).err(), invalid);
    assert_eq!(Two::reserve(0, max, max / 2).err(), invalid);
    assert!(Two::reserve(max - 7, max, 2).is_ok());
    assert_eq!(Two::reserve(max - 6, max, 2).err(), invalid);
}
