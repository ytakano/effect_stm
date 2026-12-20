//! Exercise generated calls, including the real TL2 limit and retry policy.
#![forbid(unsafe_code)]

use stm::{
    Attempt, Backend, ConflictReason, Counters, Error, Fault, Policy, Rebase, RebaseError, Report,
};
use stm_backends::{Tl2, Tl2WithCounters as Inner, model};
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

// Start two reservations below saturation. On the first commit, update
// the source after the read but before the destination lock is acquired.
// Both commits and the automatic retry run on the same real TL2 store.
struct NearLimit;
type Store<const N: usize> = <Inner as Backend>::Store<N>;

struct Tx<'a, const N: usize, const R: usize, const W: usize> {
    inner: <Inner as Backend>::Tx<'a, N, R, W>,
    rival: Option<&'a Store<N>>,
}

impl Backend for NearLimit {
    const ID: &'static str = "tl2-near-limit";
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = (<Inner as Backend>::Scratch<R, W>, bool);
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        model::tl2_near_exhaustion(initial)
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        Inner::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        (Inner::scratch(), true)
    }

    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        Inner::take_counters(&mut scratch.0)
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        Ok(Tx {
            inner: Inner::begin(store, &mut scratch.0)?,
            rival: core::mem::take(&mut scratch.1).then_some(store),
        })
    }
}

impl Rebase for NearLimit {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        Inner::rebase(store)
    }
}

impl<const N: usize, const R: usize, const W: usize> Attempt for Tx<'_, N, R, W> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.inner.read(slot)
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.inner.write(slot, value)
    }

    fn commit(self) -> Result<(), Fault> {
        if let Some(store) = self.rival {
            let mut cx = Tl2::scratch::<0, 1>();
            let mut rival = Tl2::begin(store, &mut cx).unwrap();
            rival.write(0, 30).unwrap();
            rival.commit().unwrap();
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
    run::<Inner>().unwrap();
}
