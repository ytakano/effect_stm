//! Generated calls at short and real counter limits, before and after maintenance.
#![forbid(unsafe_code)]
// Private copies for physical-image and fault-injection checks.
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/chains.rs");
}

use crate::images::chains;
use stm::{
    Attempt, Backend, ConflictReason, Counters, Error, Fault, Policy, Rebase, RebaseError, Report,
};
use stm_backends::{
    Dcotl, DcotlWithCounters, Dctl, DctlWithCounters, GlobalLock, Multiverse,
    MultiverseWithCounters, Norec, NorecWithCounters, Tl2, Tl2WithCounters, TwoPlsf,
    TwoPlsfWithCounters, model::FixedFixture,
};
#[cfg(feature = "version64")]
use stm_backends::{
    DcotlWide, DcotlWideWithCounters, DctlWide, DctlWideWithCounters, MultiverseWide,
    MultiverseWideWithCounters, NorecWide, NorecWideWithCounters, Tl2Wide, Tl2WideWithCounters,
    TwoPlsfWide, TwoPlsfWideWithCounters,
};
use stm_workloads::explicit::bank;

#[path = "rebase/cycles.rs"]
mod cycles;
#[path = "support/fixture.rs"]
mod fixture;

stm::stm_module! {
    pub mod pair {
        pub transaction copy(src: Var<u32>, dst: Var<u32>) -> u32 {
            let x = read(src);
            write(dst, x);
            x
        }
        pub transaction get(x: Var<u32>) -> u32 { read(x) }
    }
}

// These are real rival attempts. A writer intervenes once, while a
// reader blocks each upgrade until the driver disarms it.
#[derive(Clone, Copy)]
enum Rival {
    None,
    Write { slot: usize, updates: u32 },
    Reader,
}

thread_local! {
    static RIVAL: std::cell::Cell<Rival> = const { std::cell::Cell::new(Rival::None) };
}

struct Boundary<B, const NEAR: bool>(std::marker::PhantomData<B>);

struct Tx<'a, B: Backend, const N: usize, const R: usize, const W: usize> {
    inner: B::Tx<'a, N, R, W>,
    store: &'a B::Store<N>,
}

impl<B: FixedFixture, const NEAR: bool> Backend for Boundary<B, NEAR> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, B, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> B::Store<N> {
        if NEAR {
            B::near_boundary(initial)
        } else {
            B::init(initial)
        }
    }

    fn into_values<const N: usize>(store: B::Store<N>) -> [u32; N] {
        B::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        B::scratch()
    }

    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        B::take_counters(scratch)
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a B::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        Ok(Tx {
            inner: B::begin(store, scratch)?,
            store,
        })
    }
}

impl<B: FixedFixture, const NEAR: bool> Rebase for Boundary<B, NEAR> {
    fn rebase<const N: usize>(store: &mut B::Store<N>) -> Result<(), RebaseError> {
        B::rebase(store)
    }
}

impl<B: Backend, const N: usize, const R: usize, const W: usize> Attempt for Tx<'_, B, N, R, W> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.inner.read(slot)
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.inner.write(slot, value)
    }

    fn commit(self) -> Result<(), Fault> {
        match RIVAL.get() {
            Rival::None => (),
            Rival::Write { slot, updates } => {
                RIVAL.set(Rival::None);
                let mut cx = B::scratch::<0, 1>();
                for n in 0..updates {
                    let mut rival = B::begin(self.store, &mut cx).unwrap();
                    rival.write(slot, 30 + n).unwrap();
                    rival.commit().unwrap();
                }
            }
            Rival::Reader => {
                let mut cx = B::scratch::<1, 0>();
                let mut reader = B::begin(self.store, &mut cx).unwrap();
                reader.read(0).unwrap();
                let result = self.inner.commit();
                reader.commit().unwrap();
                return result;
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
    tl2_boundary::<Tl2WithCounters>();
    #[cfg(feature = "version64")]
    tl2_boundary::<Tl2WideWithCounters>();
}

fn tl2_boundary<B: FixedFixture>() {
    for limit in [1, 4] {
        let mut db =
            pair::Stm::<Boundary<B, true>>::with_layout(pair::Layout::fixed::<u32, 2>([10, 20]))
                .unwrap();
        let mut cx = pair::Context::<_, 1, 1>::new();
        let policy = Policy::max_attempts(limit).unwrap();
        let copy = |db: &pair::Stm<Boundary<B, true>, 2>, cx: &mut _| {
            pair::copy::bind(db, db.values().at(0).unwrap(), db.values().at(1).unwrap())
                .unwrap()
                .run(cx, policy)
        };
        RIVAL.set(Rival::Write {
            slot: 0,
            updates: 1,
        });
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
            let get = pair::get::bind(&db, db.values().at(slot).unwrap()).unwrap();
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
    norec_boundary::<NorecWithCounters>();
    #[cfg(feature = "version64")]
    norec_boundary::<NorecWideWithCounters>();
}

fn norec_boundary<B: FixedFixture>() {
    let mut db =
        pair::Stm::<Boundary<B, true>>::with_layout(pair::Layout::fixed::<u32, 3>([10, 20, 0]))
            .unwrap();
    let mut cx = pair::Context::<_, 1, 1>::new();
    let policy = Policy::max_attempts(4).unwrap();
    let copy = |db: &pair::Stm<Boundary<B, true>, 3>, cx: &mut _| {
        pair::copy::bind(db, db.values().at(0).unwrap(), db.values().at(1).unwrap())
            .unwrap()
            .run(cx, policy)
    };
    RIVAL.set(Rival::Write {
        slot: 2,
        updates: 2,
    });
    assert_eq!(copy(&db, &mut cx), once(Err(Error::VersionExhausted)));
    for (slot, expected) in [10, 20, 31].into_iter().enumerate() {
        let get = pair::get::bind(&db, db.values().at(slot).unwrap()).unwrap();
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

macro_rules! fixed_backends {
    ($run:ident) => {{
        $run::<Tl2>().unwrap();
        $run::<Tl2WithCounters>().unwrap();
        $run::<Norec>().unwrap();
        $run::<NorecWithCounters>().unwrap();
        #[cfg(feature = "version64")]
        {
            $run::<Tl2Wide>().unwrap();
            $run::<Tl2WideWithCounters>().unwrap();
            $run::<NorecWide>().unwrap();
            $run::<NorecWideWithCounters>().unwrap();
        }
        $run::<Multiverse>().unwrap();
        $run::<MultiverseWithCounters>().unwrap();
        $run::<TwoPlsf>().unwrap();
        $run::<TwoPlsfWithCounters>().unwrap();
        $run::<Dctl>().unwrap();
        $run::<DctlWithCounters>().unwrap();
        $run::<Dcotl>().unwrap();
        $run::<DcotlWithCounters>().unwrap();
        #[cfg(feature = "version64")]
        {
            $run::<MultiverseWide>().unwrap();
            $run::<MultiverseWideWithCounters>().unwrap();
            $run::<TwoPlsfWide>().unwrap();
            $run::<TwoPlsfWideWithCounters>().unwrap();
            $run::<DctlWide>().unwrap();
            $run::<DctlWideWithCounters>().unwrap();
            $run::<DcotlWide>().unwrap();
            $run::<DcotlWideWithCounters>().unwrap();
        }
    }};
}

#[test]
fn typed_pool_keeps_its_reservation_links_and_free_node_generation() {
    fn run<B: Rebase>() -> Result<(), Error> {
        use chains::{Context, Image, Reading, pop, prepend};
        let mut db = Image::<B, 21>::pool::<4, crate::images::chains::ListNode, stm::FreeList>(1)?;
        let mut cx = Context::<B, 19, 6>::new();
        let policy = Policy::max_attempts(3)?;
        let first = Reading { id: 11, value: 12 };
        let second = Reading { id: 21, value: 22 };
        let third = Reading { id: 31, value: 32 };
        for x in [first, second] {
            let call = prepend::bind(&db, db.pool_for_worker(0), x)?;
            assert_eq!(call.run(&mut cx, policy), once(Ok(1)));
        }
        db.rebase().unwrap();
        let call = pop::bind(&db, db.pool_for_worker(0))?;
        assert_eq!(call.run(&mut cx, policy), once(Ok(second)));
        db.rebase().unwrap();
        for slot in 1..20 {
            assert_eq!(db.probe(slot).err(), Some(Error::OutOfBounds));
        }
        db.probe(0)?;
        db.probe(20)?;
        let call = prepend::bind(&db, db.pool_for_worker(0), third)?;
        assert_eq!(call.run(&mut cx, policy), once(Ok(1)));
        db.rebase().unwrap();
        // The missing key forces traversal into the generation-one
        // successor of the reused generation-two head.
        let miss = chains::erase::bind(&db, db.pool_for_worker(0), 99)?;
        assert_eq!(miss.run(&mut cx, policy), once(Ok(0)));
        assert_eq!(
            db.image(),
            [
                0, 18, 0, 3, 11, 12, 0, 5, 31, 32, 9, 0, 0, 0, 4, 0, 0, 0, 0, 3, 0
            ]
        );
        Ok(())
    }
    fixed_backends!(run);
}

impl<B: Rebase> Rebase for fixture::Fixture<B> {
    fn rebase<const N: usize>(store: &mut B::Store<N>) -> Result<(), RebaseError> {
        B::rebase(store)
    }
}

#[test]
fn stale_typed_references_and_exhausted_generations_stay_invalid() {
    fn run<B: Rebase>() -> Result<(), Error> {
        use chains::{Context, Image, Reading, install, peek};
        let mut cx = Context::<fixture::Fixture<B>, 8, 8>::new();
        let policy = Policy::max_attempts(4)?;
        // A generation-one root into a free node, then a reused node.
        // Finally, an unreferenced free node at its generation limit.
        for (image, error) in [
            ([3, 0, 2, 11, 12, 0, 0, 1], Error::InvalidRef),
            ([3, 0, 5, 21, 22, 0, 0, 0], Error::InvalidRef),
            (
                [0, 0, u32::MAX - 1, 31, 32, 0, 0, 1],
                Error::GenerationExhausted,
            ),
        ] {
            let mut db = fixture::from_snapshot(image, || {
                Image::<fixture::Fixture<B>, 8>::pool::<
                    1,
                    crate::images::chains::TreeNode,
                    stm::FreeList,
                >(0)
            })?;
            for phase in 0..=2 {
                if phase != 0 {
                    db.rebase().unwrap();
                }
                let pool = db.pool_for_worker(0);
                let report = if error == Error::InvalidRef {
                    peek::bind(&db, pool, phase == 1)?.run(&mut cx, policy)
                } else {
                    let x = Reading { id: 41, value: 42 };
                    install::bind(&db, pool, x)?.run(&mut cx, policy)
                };
                assert_eq!(report, once(Err(error)));
            }
            assert_eq!(db.image(), image);
        }
        Ok(())
    }
    fixed_backends!(run);
}

#[test]
fn global_lock_releases_after_a_buffered_debit_without_maintenance() {
    let db =
        bank::Stm::<GlobalLock>::with_layout(bank::Layout::fixed::<u32, 2>([1, u32::MAX])).unwrap();
    let mut cx = bank::Context::<_, 2, 2>::new();
    let policy = Policy::max_attempts(4).unwrap();
    let transfer = |from, to| {
        bank::transfer::bind(
            &db,
            db.values().at(from).unwrap(),
            db.values().at(to).unwrap(),
            1,
        )
        .unwrap()
    };
    for _ in 0..2 {
        assert_eq!(
            transfer(0, 1).run(&mut cx, policy),
            once(Err(Error::Arithmetic))
        );
        for (slot, x) in [1, u32::MAX].into_iter().enumerate() {
            let read = bank::read_one::bind(&db, db.values().at(slot).unwrap()).unwrap();
            assert_eq!(read.run(&mut cx, policy), once(Ok(x)));
        }
        assert_eq!(transfer(1, 0).run(&mut cx, policy), once(Ok(u32::MAX - 1)));
        assert_eq!(transfer(0, 1).run(&mut cx, policy), once(Ok(1)));
    }
    assert_eq!(db.into_values(), [1, u32::MAX]);
}
