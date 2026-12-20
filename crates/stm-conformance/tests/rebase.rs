//! Exercise generated calls, including the real TL2 and NOrec limits and retry policy.
#![forbid(unsafe_code)]

use stm::{
    Attempt, Backend, ConflictReason, Counters, Error, Fault, Policy, Rebase, RebaseError, Report,
};
use stm_backends::{Norec, NorecWithCounters, Tl2, Tl2WithCounters, model::SegmentFixture};
use stm_workloads::chains;

stm::stm_module! {
    pub mod pair {
        pub transaction copy(src: Var, dst: Var) -> u32 {
            let x = read(src);
            write(dst, x);
            x
        }
        pub transaction get(x: Var) -> u32 { read(x) }
    }
}

// Start two updates below saturation. TL2 sees the source change and
// aborts after taking the last version. NOrec sees two unrelated updates
// and revalidates successfully before detecting exhaustion.
type NearLimit = Boundary<Tl2WithCounters, 0, 1>;
type NearSequence = Boundary<NorecWithCounters, 2, 2>;

struct Boundary<B, const SLOT: usize, const UPDATES: u32>(std::marker::PhantomData<B>);

struct Tx<
    'a,
    B: Backend,
    const N: usize,
    const R: usize,
    const W: usize,
    const SLOT: usize,
    const UPDATES: u32,
> {
    inner: B::Tx<'a, N, R, W>,
    rival: Option<&'a B::Store<N>>,
}

impl<B: SegmentFixture, const SLOT: usize, const UPDATES: u32> Backend
    for Boundary<B, SLOT, UPDATES>
{
    const ID: &'static str = if SLOT == 0 {
        "tl2-near-limit"
    } else {
        "norec-near-limit"
    };
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = (B::Scratch<R, W>, bool);
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, B, N, R, W, SLOT, UPDATES>;

    fn init<const N: usize>(initial: [u32; N]) -> B::Store<N> {
        B::near_limit(initial)
    }

    fn into_values<const N: usize>(store: B::Store<N>) -> [u32; N] {
        B::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        (B::scratch(), true)
    }

    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        B::take_counters(&mut scratch.0)
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a B::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        Ok(Tx {
            inner: B::begin(store, &mut scratch.0)?,
            rival: core::mem::take(&mut scratch.1).then_some(store),
        })
    }
}

impl<B: SegmentFixture, const SLOT: usize, const UPDATES: u32> Rebase
    for Boundary<B, SLOT, UPDATES>
{
    fn rebase<const N: usize>(store: &mut B::Store<N>) -> Result<(), RebaseError> {
        B::rebase(store)
    }
}

impl<
    B: Backend,
    const N: usize,
    const R: usize,
    const W: usize,
    const SLOT: usize,
    const UPDATES: u32,
> Attempt for Tx<'_, B, N, R, W, SLOT, UPDATES>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.inner.read(slot)
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.inner.write(slot, value)
    }

    fn commit(self) -> Result<(), Fault> {
        if let Some(store) = self.rival {
            let mut cx = B::scratch::<0, 1>();
            for n in 0..UPDATES {
                let mut rival = B::begin(store, &mut cx).unwrap();
                rival.write(SLOT, 30 + n).unwrap();
                rival.commit().unwrap();
            }
        }
        self.inner.commit()
    }

    fn abort(self) {
        self.inner.abort();
    }
}

fn once<T>(result: Result<T, Error>) -> Report<T> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

#[test]
fn exhausted_request_ends_before_maintenance_and_rebinding() {
    for limit in [1, 4] {
        let mut db = pair::Stm::<NearLimit, 2>::new([10, 20]);
        let mut cx = pair::Context::<_, 1, 1>::new();
        let policy = Policy::max_attempts(limit).unwrap();
        let copy = |db: &pair::Stm<NearLimit, 2>, cx: &mut _| {
            pair::copy::bind(db, db.tvar(0).unwrap(), db.tvar(1).unwrap())
                .unwrap()
                .run(cx, policy)
        };
        let result = copy(&db, &mut cx);
        if limit == 1 {
            assert_eq!(
                result,
                Report {
                    result: Err(Error::RetryLimit {
                        last: ConflictReason::Validation
                    }),
                    attempts: 1,
                    conflicts: 1,
                }
            );
            assert_eq!(copy(&db, &mut cx), once(Err(Error::VersionExhausted)));
        } else {
            assert_eq!(
                result,
                Report {
                    result: Err(Error::VersionExhausted),
                    attempts: 2,
                    conflicts: 1,
                }
            );
        }
        for (slot, value) in [30, 20].into_iter().enumerate() {
            let get = pair::get::bind(&db, db.tvar(slot).unwrap()).unwrap();
            assert_eq!(get.run(&mut cx, policy), once(Ok(value)));
        }
        db.rebase().unwrap();
        assert_eq!(
            cx.take_counters(),
            Some(Counters {
                cas_attempts: Some(3),
                validations: Some(1),
                scanned_entries: Some(1),
            })
        );
        assert_eq!(copy(&db, &mut cx), once(Ok(30)));
        assert_eq!(
            cx.take_counters(),
            Some(Counters {
                cas_attempts: Some(2),
                validations: Some(1),
                scanned_entries: Some(1),
            })
        );
        assert_eq!(db.into_values(), [30, 30]);
    }
}

#[test]
fn successful_norec_revalidation_exhausts_before_a_second_cas() {
    let mut db = pair::Stm::<NearSequence, 3>::new([10, 20, 0]);
    let mut cx = pair::Context::<_, 1, 1>::new();
    let policy = Policy::max_attempts(4).unwrap();
    let copy = |db: &pair::Stm<NearSequence, 3>, cx: &mut _| {
        pair::copy::bind(db, db.tvar(0).unwrap(), db.tvar(1).unwrap())
            .unwrap()
            .run(cx, policy)
    };
    assert_eq!(copy(&db, &mut cx), once(Err(Error::VersionExhausted)));
    for (slot, expected) in [10, 20, 31].into_iter().enumerate() {
        let get = pair::get::bind(&db, db.tvar(slot).unwrap()).unwrap();
        assert_eq!(get.run(&mut cx, policy), once(Ok(expected)));
    }
    db.rebase().unwrap();
    assert_eq!(
        cx.take_counters(),
        Some(Counters {
            cas_attempts: Some(1),
            validations: Some(1),
            scanned_entries: Some(1),
        })
    );
    assert_eq!(copy(&db, &mut cx), once(Ok(10)));
    assert_eq!(db.into_values(), [10, 10, 31]);
}

#[test]
fn typed_pool_keeps_its_reservation_links_and_free_node_generation() {
    fn run<B: Rebase>() -> Result<(), Error> {
        use chains::{Context, Reading, Stm, pop, prepend};
        let mut db = Stm::<B, 21>::with_typed_pool::<4, 1, Reading, stm::FreeList>(1)?;
        let mut cx = Context::<B, 19, 6>::new();
        let policy = Policy::max_attempts(3)?;
        let first = Reading { id: 11, value: 12 };
        let second = Reading { id: 21, value: 22 };
        let third = Reading { id: 31, value: 32 };
        for x in [first, second] {
            let call = prepend::bind(&db, db.pool_for_worker(0)?, x)?;
            assert_eq!(call.run(&mut cx, policy), once(Ok(1)));
        }
        db.rebase().unwrap();
        let call = pop::bind(&db, db.pool_for_worker(0)?)?;
        assert_eq!(call.run(&mut cx, policy), once(Ok(second)));
        db.rebase().unwrap();
        for slot in 1..20 {
            assert_eq!(db.tvar(slot).err(), Some(Error::OutOfBounds));
        }
        db.tvar(0)?;
        db.tvar(20)?;
        let call = prepend::bind(&db, db.pool_for_worker(0)?, third)?;
        assert_eq!(call.run(&mut cx, policy), once(Ok(1)));
        db.rebase().unwrap();
        // The reused head has generation 2, and still links to generation 1.
        assert_eq!(
            db.into_values(),
            [
                0, 18, 0, 3, 11, 12, 0, 5, 31, 32, 9, 0, 0, 0, 4, 0, 0, 0, 0, 3, 0
            ]
        );
        Ok(())
    }
    run::<Tl2>().unwrap();
    run::<Tl2WithCounters>().unwrap();
    run::<Norec>().unwrap();
    run::<NorecWithCounters>().unwrap();
}
