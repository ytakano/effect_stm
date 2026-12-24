//! D2 and D3 on host-owned physical segments.
#![forbid(unsafe_code)]
#[path = "segmented/program.rs"]
mod program;
use program::grow;
use stm::{
    Error, Policy, PoolOwner,
    SegmentedError::{PoolExhausted, Stm},
    SegmentedReport,
};
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
use stm_host::{GrowthError, InitError, Manager, spi::PoolStore};
use stm_spi::{Attempt, Backend, ConflictReason, Fault, SegmentedBackend};

macro_rules! all_backends {
    ($check:ident $(, $arg:expr)*) => {
        $check::<GlobalLock>($($arg),*);
        $check::<stm_backends::SsStm>($($arg),*);
        $check::<stm_backends::SsStmBase>($($arg),*);
        $check::<Tl2>($($arg),*);
        $check::<Norec>($($arg),*);
        $check::<Dctl>($($arg),*);
        $check::<Dcotl>($($arg),*);
        $check::<TwoPlsf>($($arg),*);
        $check::<Multiverse>($($arg),*);
    #[cfg(feature = "version32")]
    {
        $check::<stm_backends::v32::SsStm>($($arg),*);
        $check::<stm_backends::v32::SsStmBase>($($arg),*);
        $check::<stm_backends::v32::Tl2>($($arg),*);
        $check::<stm_backends::v32::Norec>($($arg),*);
        $check::<stm_backends::v32::Dctl>($($arg),*);
        $check::<stm_backends::v32::Dcotl>($($arg),*);
        $check::<stm_backends::v32::TwoPlsf>($($arg),*);
        $check::<stm_backends::v32::Multiverse>($($arg),*);
    }
    }
}

fn same_tick<B: Backend>() -> bool {
    B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-")
}

fn after_other_writer<B: Backend>() -> (u32, u32) {
    if same_tick::<B>() { (2, 1) } else { (1, 0) }
}

type Db<B> = PoolStore<B, 14, 2, 2, grow::Node>;

fn policy() -> Policy {
    Policy::max_attempts(3).unwrap()
}

fn snapshot<O: PoolOwner>(db: &O, len: usize) -> Vec<u32> {
    let mut scratch = O::Backend::scratch::<32, 0>();
    // A distinct DCTL observer may need a fresh start after seeing
    // a same-tick write. This is independent of the request under test.
    let mut retry = same_tick::<O::Backend>();
    loop {
        let mut tx = match db.begin(&mut scratch) {
            Err(stm_spi::BeginError::Fault(Fault::Conflict(ConflictReason::Read))) if retry => {
                retry = false;
                continue;
            }
            result => result.unwrap(),
        };
        let result = (0..len).map(|i| tx.read(i)).collect::<Result<Vec<_>, _>>();
        if retry && result == Err(Fault::Conflict(ConflictReason::Read)) {
            tx.abort();
            retry = false;
            continue;
        }
        let cells = result.unwrap();
        tx.commit().unwrap();
        return cells;
    }
}

// Only test fixtures may corrupt the low-level representation.
fn inject<O: PoolOwner>(db: &O, slot: usize, value: u32) {
    let mut scratch = O::Backend::scratch::<1, 1>();
    let mut tx = db.begin(&mut scratch).unwrap();
    tx.write(slot, value).unwrap();
    tx.commit().unwrap();
}

fn once<T: std::fmt::Debug + PartialEq>(
    report: SegmentedReport<T>,
    expected: Result<T, stm::SegmentedError>,
) {
    assert_eq!(report.result, expected);
    assert_eq!((report.attempts, report.conflicts), (1, 0));
}

fn exhaustion<B: SegmentedBackend>() {
    let db = Db::<B>::try_new([0; 14], 1, u64::MAX).unwrap();
    let mut cx = grow::Context::<B, 32, 32>::new();
    let p = || grow::fixture::pool(&db);
    let before = snapshot(&db, 20);
    for cond in [false, true] {
        once(
            grow::fixture::condition(&db, p(), cond)
                .unwrap()
                .run(&mut cx, policy()),
            Err(Stm(Error::WouldBlock)),
        );
        assert_eq!(snapshot(&db, 20), before);
    }
    once(
        grow::fixture::one(&db, p(), 7)
            .unwrap()
            .run(&mut cx, policy()),
        Ok(7),
    );
    let saved = snapshot(&db, 20);
    assert_eq!(&saved[0..5], &[9, 0, 2, 1, 1]);
    let shortage = PoolExhausted {
        owner: db.owner_id(),
        required: 2,
    };
    once(
        grow::fixture::pair(&db, p(), 8)
            .unwrap()
            .run(&mut cx, policy()),
        Err(shortage),
    );
    assert_eq!(snapshot(&db, 20), saved);
    once(
        grow::fixture::free_first(&db, p())
            .unwrap()
            .run(&mut cx, policy()),
        Err(shortage),
    );
    assert_eq!(snapshot(&db, 20), saved);
    for mode in [0, 1] {
        once(
            grow::fixture::invalid(&db, p(), mode)
                .unwrap()
                .run(&mut cx, policy()),
            Err(Stm(Error::InvalidRef)),
        );
        assert_eq!(snapshot(&db, 20), saved);
    }
    once(
        grow::fixture::release_midway(&db, p())
            .unwrap()
            .run(&mut cx, policy()),
        Ok(0),
    );
    let full = snapshot(&db, 20);
    assert_eq!(&full[0..5], &[18, 0, 0, 0, 1]);
    once(
        grow::fixture::one(&db, p(), 1)
            .unwrap()
            .run(&mut cx, policy()),
        Err(PoolExhausted {
            owner: db.owner_id(),
            required: 1,
        }),
    );
    assert_eq!(snapshot(&db, 20), full);
    let other = Db::<B>::try_new([0; 14], 0, u64::MAX).unwrap();
    assert!(matches!(
        grow::fixture::one(&other, p(), 1),
        Err(Error::ForeignStore)
    ));
    once(
        grow::fixture::one(&other, grow::fixture::pool(&other), 1)
            .unwrap()
            .run(&mut cx, policy()),
        Err(PoolExhausted {
            owner: other.owner_id(),
            required: 1,
        }),
    );
}

fn invalid_state<B: SegmentedBackend>() {
    let db = Db::<B>::try_new([0; 14], 1, u64::MAX).unwrap();
    let mut cx = grow::Context::<B, 32, 32>::new();
    let clean = snapshot(&db, 20);
    let mut manager = Manager::<B>::new(policy()).unwrap();
    for (slot, value, reason) in [
        (2, 3, Error::InvalidRef),  // Head in an unpublished segment.
        (16, 3, Error::InvalidRef), // Next number in an unpublished segment.
        (4, u32::MAX, Error::InvalidRef),
        (3, 0, Error::InvalidRef),
        (14, (u32::MAX >> 3) << 1, Error::GenerationExhausted),
    ] {
        inject(&db, slot, value);
        let before = snapshot(&db, 20);
        once(
            grow::fixture::one(&db, grow::fixture::pool(&db), 3)
                .unwrap()
                .run(&mut cx, policy()),
            Err(Stm(reason)),
        );
        let growth = stm_host::GrowthPolicy {
            max_additions: 1,
            max_resubmissions: 1,
        };
        let call = grow::fixture::one(&db, grow::fixture::pool(&db), 3).unwrap();
        let run = stm_host::run_with_growth(call, &mut cx, policy(), &mut manager, growth);
        once(run.user, Err(Stm(reason)));
        assert!(matches!(run.status, stm_host::GrowthStatus::Complete));
        assert_eq!((run.additions, run.resubmissions), (0, 0));
        assert_eq!(run.management_counts, stm_host::Counts::default());
        assert_eq!(snapshot(&db, 20), before);
        inject(&db, slot, clean[slot]);
    }
    inject(&db, 0, 11); // Generation one, number three, unpublished.
    let before = snapshot(&db, 20);
    once(
        grow::fixture::invalid(&db, grow::fixture::pool(&db), 0)
            .unwrap()
            .run(&mut cx, policy()),
        Err(Stm(Error::InvalidRef)),
    );
    assert_eq!(snapshot(&db, 20), before);
    inject(&db, 0, 0);
    assert_eq!(snapshot(&db, 20), clean);
    once(
        grow::fixture::one(&db, grow::fixture::pool(&db), 3)
            .unwrap()
            .run(&mut cx, policy()),
        Ok(3),
    );
}

fn typed<B: SegmentedBackend>() {
    type Typed<B> = PoolStore<B, 15, 2, 1, grow::DataNode>;
    let db = Typed::<B>::try_new([0; 15], 2, u64::MAX).unwrap();
    let other = Typed::<B>::try_new([0; 15], 1, u64::MAX).unwrap();
    let input = grow::Data {
        ok: true,
        count: 0x1234_5678_9abc_def0,
    };
    assert!(matches!(
        grow::fixture::prefix(&db).at(1),
        Err(Error::OutOfBounds)
    ));
    assert!(matches!(
        grow::fixture::prefix(&db).slice::<2>(0),
        Err(Error::OutOfBounds)
    ));
    assert!(matches!(
        grow::fixture::prefix(&db).slice::<2>(usize::MAX),
        Err(Error::OutOfBounds)
    ));
    assert!(matches!(
        grow::fixture::prefix(&db).slice::<1>(usize::MAX),
        Err(Error::OutOfBounds)
    ));
    assert!(matches!(
        grow::fixture::typed(
            &db,
            grow::fixture::pool(&db),
            input,
            grow::fixture::prefix(&other).at(0).unwrap()
        ),
        Err(Error::ForeignStore)
    ));
    let mut cx = grow::Context::<B, 32, 32>::new();
    once(
        grow::fixture::typed(
            &db,
            grow::fixture::pool(&db),
            input,
            grow::fixture::prefix(&db).at(0).unwrap(),
        )
        .unwrap()
        .run(&mut cx, policy()),
        Ok(input),
    );
    let saved = snapshot(&db, 25);
    assert_eq!(&saved[..6], &[1, 5, 0, 0, 0, 2]);
    assert_eq!(
        &saved[15..],
        &[3, 1, 0x9abc_def0, 0x1234_5678, 6, 3, 0, 0, 0, 0]
    );
    once(
        grow::fixture::stale_target(&db, grow::fixture::pool(&db))
            .unwrap()
            .run(&mut cx, policy()),
        Err(Stm(Error::InvalidRef)),
    );
    assert_eq!(snapshot(&db, 25), saved);
    once(
        grow::fixture::stale_target(&db, grow::fixture::pool(&db))
            .unwrap()
            .run(&mut cx, policy()),
        Err(Stm(Error::InvalidRef)),
    );
    assert_eq!(snapshot(&db, 25), saved);
}

#[test]
fn host_backends_obey_the_same_dynamic_contract() {
    fn check<B: SegmentedBackend>() {
        exhaustion::<B>();
        invalid_state::<B>();
        typed::<B>();
    }
    all_backends!(check);
}

#[test]
fn shape_budget_and_exact_log_boundaries() {
    assert_eq!(
        PoolStore::<Tl2, 13, 2, 1>::try_new([0; 13], 1, u64::MAX).err(),
        Some(InitError::InvalidShape)
    );
    assert_eq!(
        PoolStore::<Tl2, 14, 2, { 1 << 30 }>::try_new([0; 14], 1, u64::MAX).err(),
        Some(InitError::InvalidShape)
    );
    assert_eq!(
        Db::<Tl2>::try_new([0; 14], 3, u64::MAX).err(),
        Some(InitError::InvalidShape)
    );
    all_backends!(exact_logs);
}

fn exact_logs<B: SegmentedBackend>() {
    let db = Db::<B>::try_new([0; 14], 2, u64::MAX).unwrap();
    let initial = snapshot(&db, 26);
    let run = || grow::fixture::pair(&db, grow::fixture::pool(&db), 2).unwrap();
    // The generation is the first shared read even if the body never
    // runs. Repeated reads of that same slot require no further capacity.
    let mut empty = grow::Context::<B, 0, 10>::new();
    let mut single = B::scratch::<1, 0>();
    for _ in 0..2 {
        once(run().run(&mut empty, policy()), Err(Stm(Error::ReadFull)));
        let mut tx = stm_spi::SegmentedStore::begin(&db, &mut single).unwrap();
        assert_eq!(tx.read(13), Ok(0));
        assert_eq!(tx.read(4), Err(Fault::ReadFull));
        tx.abort();
        assert_eq!(snapshot(&db, 26), initial);
    }
    let mut small = grow::Context::<B, 7, 10>::new();
    once(run().run(&mut small, policy()), Err(Stm(Error::ReadFull)));
    assert_eq!(snapshot(&db, 26), initial);
    let mut narrow = grow::Context::<B, 8, 9>::new();
    once(run().run(&mut narrow, policy()), Err(Stm(Error::WriteFull)));
    assert_eq!(snapshot(&db, 26), initial);
    let mut exact = grow::Context::<B, 8, 10>::new();
    for budget in 0..grow::pair::K {
        once(
            run().run(&mut exact, policy().with_instruction_budget(budget)),
            Err(Stm(Error::Budget)),
        );
        assert_eq!(snapshot(&db, 26), initial);
    }
    once(
        run().run(&mut exact, policy().with_instruction_budget(grow::pair::K)),
        Ok(3),
    );
    once(
        run().run(
            &mut exact,
            policy().with_instruction_budget(grow::pair::K + 1),
        ),
        Ok(3),
    );
}

#[test]
fn budget_includes_the_table_and_only_initialized_segments() {
    fn check<B: SegmentedBackend>() {
        const S: usize = 2;
        const L: usize = 2;
        const C: usize = 2;
        for k in [0, 1, S] {
            let bytes = (size_of::<Db<B>>()
                + S * (size_of::<Vec<B::Cell>>() + 2 * size_of::<usize>() + size_of::<Vec<u32>>())
                + k * L * size_of::<u32>()
                + k * L * (1 + C) * size_of::<B::Cell>()) as u64;
            let db = Db::<B>::try_new([0; 14], k, bytes).unwrap();
            let cells = snapshot(&db, 14 + k * L * (1 + C));
            let amount = |i: usize| u64::from(cells[i]) | (u64::from(cells[i + 1]) << 32);
            assert_eq!(amount(7), bytes);
            assert_eq!(amount(9), 0);
            assert_eq!(amount(11), bytes);
            assert_eq!(
                Db::<B>::try_new([0; 14], k, bytes - 1).err(),
                Some(InitError::Budget)
            );
        }
    }
    all_backends!(check);
}

#[test]
fn shortage_reports_the_required_count_even_beyond_maximum_capacity() {
    fn check<B: SegmentedBackend>() {
        let db = PoolStore::<B, 14, 1, 1>::try_new([0; 14], 1, u64::MAX).unwrap();
        let saved = snapshot(&db, 16);
        let mut cx = grow::Context::<B, 16, 16>::new();
        let mut manager = Manager::new(policy()).unwrap();
        for _ in 0..2 {
            let user = grow::fixture::impossible(&db, grow::fixture::pool(&db))
                .unwrap()
                .run(&mut cx, policy());
            assert_eq!((user.attempts, user.conflicts), (1, 0));
            let shortage = user.result.unwrap_err();
            assert_eq!(
                shortage,
                PoolExhausted {
                    owner: db.owner_id(),
                    required: 2
                }
            );
            let rejected = db.reserve(shortage, &mut manager);
            assert_eq!(
                (
                    rejected.attempts,
                    rejected.conflicts,
                    rejected.result.unwrap_err()
                ),
                (0, 0, GrowthError::Capacity)
            );
            assert_eq!(snapshot(&db, 16), saved);
        }
    }
    all_backends!(check);
}

fn resubmit<B: SegmentedBackend>(free_before_reservation: bool) {
    let db = Db::<B>::try_new([0; 14], 1, u64::MAX).unwrap();
    let mut user = grow::Context::<B, 32, 32>::new();
    let mut manager = Manager::new(policy()).unwrap();
    let mut other = grow::Context::<B, 32, 32>::new();
    for cond in [true, false] {
        let error = grow::fixture::condition(&db, grow::fixture::pool(&db), cond)
            .unwrap()
            .run(&mut user, policy())
            .result
            .unwrap_err();
        assert_eq!(error, Stm(Error::WouldBlock));
        let rejected = db.reserve(error, &mut manager);
        assert_eq!(
            (
                rejected.result.unwrap_err(),
                rejected.attempts,
                rejected.conflicts
            ),
            (GrowthError::NotShortage, 0, 0)
        );
    }
    once(
        grow::fixture::one(&db, grow::fixture::pool(&db), 7)
            .unwrap()
            .run(&mut user, policy()),
        Ok(7),
    );
    let pair = || grow::fixture::pair(&db, grow::fixture::pool(&db), 41).unwrap();
    let saved = snapshot(&db, 20);
    let first = pair().run(&mut user, policy());
    let shortage = first.result.unwrap_err();
    assert_eq!((first.attempts, first.conflicts), (1, 0));
    assert_eq!(
        shortage,
        PoolExhausted {
            owner: db.owner_id(),
            required: 2
        }
    );
    assert_eq!(snapshot(&db, 20), saved);
    let pop = || grow::fixture::pop(&db, grow::fixture::pool(&db)).unwrap();
    if free_before_reservation {
        once(pop().run(&mut other, policy()), Ok(7));
    }
    let request = db.reserve(shortage, &mut manager);
    let counts = if free_before_reservation {
        after_other_writer::<B>()
    } else {
        (1, 0)
    };
    assert_eq!((request.attempts, request.conflicts), counts);
    let right = request.result.unwrap();
    if free_before_reservation {
        assert!(right.is_none());
        let state = snapshot(&db, 20);
        assert_eq!(&state[2..7], &[1, 2, 1, 0, 0]);
    } else {
        let right = right.unwrap();
        // Existing operations remain possible for the whole reservation.
        // Exercise both sides of preparation on a different worker.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    once(pop().run(&mut other, policy()), Ok(7));
                    let r = db.reserve(shortage, &mut Manager::new(policy()).unwrap());
                    assert_eq!((r.attempts, r.conflicts), after_other_writer::<B>());
                    assert!(r.result.unwrap().is_none());
                    once(
                        grow::fixture::push(&db, grow::fixture::pool(&db), 8)
                            .unwrap()
                            .run(&mut other, policy()),
                        Ok(8),
                    );
                })
                .join()
                .unwrap()
        });
        let prepared = right.prepare(&mut manager).unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    once(pop().run(&mut other, policy()), Ok(8));
                })
                .join()
                .unwrap()
        });
        let pending = snapshot(&db, 20);
        assert_eq!(&pending[2..7], &[1, 2, 1, 2, 1]);
        let done = prepared.publish(&mut manager);
        done.result.unwrap();
        assert_eq!((done.attempts, done.conflicts), (1, 0));
        let state = snapshot(&db, 26);
        assert_eq!(&state[2..7], &[3, 4, 2, 0, 1]);
        assert_eq!([state[22], state[25], state[16], state[19]], [4, 1, 2, 0]);
    }
    // Exactly one independent resubmission and no implicit further growth.
    once(pair().run(&mut user, policy()), Ok(42));
    let len = if free_before_reservation { 20 } else { 26 };
    let done = snapshot(&db, len);
    assert_eq!(done[3], if free_before_reservation { 0 } else { 2 });
    if !free_before_reservation {
        for x in [9, 10] {
            once(
                grow::fixture::push(&db, grow::fixture::pool(&db), x)
                    .unwrap()
                    .run(&mut other, policy()),
                Ok(x),
            );
        }
        let full = snapshot(&db, 26);
        let err = pair().run(&mut user, policy()).result.unwrap_err();
        let reject = db.reserve(err, &mut manager);
        assert_eq!(
            (
                reject.attempts,
                reject.conflicts,
                reject.result.unwrap_err()
            ),
            (1, 0, GrowthError::Capacity)
        );
        assert_eq!(snapshot(&db, 26), full);
    }
}

#[test]
fn check_the_new_free_head_and_bound_user_resubmission() {
    for early in [true, false] {
        all_backends!(resubmit, early);
    }
}

#[test]
fn two_bounded_expansions_from_zero_for_typed_nodes() {
    fn check<B: SegmentedBackend>() {
        let db = PoolStore::<B, 15, 2, 1, grow::DataNode>::try_new([0; 15], 0, u64::MAX).unwrap();
        let mut user = grow::Context::<B, 32, 32>::new();
        let mut manager = Manager::new(policy()).unwrap();
        let input = grow::Data {
            ok: true,
            count: 0x1234_5678_9abc_def0,
        };
        let call = || {
            grow::fixture::typed(
                &db,
                grow::fixture::pool(&db),
                input,
                grow::fixture::prefix(&db).at(0).unwrap(),
            )
            .unwrap()
        };
        for n in 1..=2 {
            let user_request = call().run(&mut user, policy());
            let err = user_request.result.unwrap_err();
            // The first access after publication uses the user's original ID.
            let counts = if n == 2 {
                after_other_writer::<B>()
            } else {
                (1, 0)
            };
            assert_eq!((user_request.attempts, user_request.conflicts), counts);
            assert_eq!(
                err,
                PoolExhausted {
                    owner: db.owner_id(),
                    required: n
                }
            );
            let reservation = db.reserve(err, &mut manager);
            assert_eq!((reservation.attempts, reservation.conflicts), (1, 0));
            let ready = reservation
                .result
                .unwrap()
                .unwrap()
                .prepare(&mut manager)
                .unwrap();
            let publication = ready.publish(&mut manager);
            assert_eq!((publication.attempts, publication.conflicts), (1, 0));
            publication.result.unwrap();
        }
        let before = snapshot(&db, 25);
        assert_eq!(&before[..8], &[0, 0, 0, 2, 2, 2, 0, 2]);
        assert_eq!(&before[15..], &[0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        once(call().run(&mut user, policy()), Ok(input));
        let after = snapshot(&db, 25);
        assert_eq!(&after[..6], &[1, 6, 0, 0, 0, 2]);
        assert_eq!(
            &after[15..],
            &[3, 0, 0, 0, 0, 3, 1, 0x9abc_def0, 0x1234_5678, 5]
        );
    }
    all_backends!(check);
}

// An integration test uses the production Manager layout, without the
// private fault injection machinery compiled into unit tests.
#[test]
fn seglist_sizes_and_exact_budget() {
    use stm_backends::{
        DcotlWithCounters, DctlWithCounters, MultiverseWithCounters, NorecWithCounters,
        Tl2WithCounters, TwoPlsfWithCounters,
    };

    fn layout<T>() -> (usize, usize) {
        (size_of::<T>(), align_of::<T>())
    }
    fn check<B: SegmentedBackend>() {
        type List<B> = PoolStore<B, 14, 2, 1, stm_workloads::explicit::seglist::Node>;
        let base = size_of::<List<B>>()
            + 2 * (size_of::<Vec<B::Cell>>() + 2 * size_of::<usize>() + size_of::<Vec<u32>>());
        let segment = 4 * size_of::<B::Cell>();
        let history = size_of::<u32>();
        let total = (base + 2 * (segment + history)) as u64;
        let db = List::<B>::try_new([0; 14], 2, total).unwrap();
        let (header, words) = db.into_values().unwrap();
        assert_eq!(words.count(), 8);
        assert_eq!(u64::from(header[7]) | u64::from(header[8]) << 32, total);
        assert_eq!(
            List::<B>::try_new([0; 14], 2, total - 1).err(),
            Some(InitError::Budget)
        );
        println!(
            "{} cell={:?} owner={:?} H(2)={base} segment={segment} total={total} scratch={:?} management_scratch={:?} manager={:?} history={history}",
            B::ID,
            layout::<B::Cell>(),
            layout::<List<B>>(),
            layout::<B::Scratch<14, 10>>(),
            layout::<B::Scratch<12, 10>>(),
            layout::<Manager<B>>()
        );
    }
    all_backends!(check);
    check::<stm_backends::SsStmWithCounters>();
    check::<Tl2WithCounters>();
    check::<NorecWithCounters>();
    check::<DctlWithCounters>();
    check::<DcotlWithCounters>();
    check::<TwoPlsfWithCounters>();
    check::<MultiverseWithCounters>();
    #[cfg(feature = "version32")]
    {
        check::<stm_backends::v32::SsStmWithCounters>();
        check::<stm_backends::v32::Tl2WithCounters>();
        check::<stm_backends::v32::NorecWithCounters>();
        check::<stm_backends::v32::DctlWithCounters>();
        check::<stm_backends::v32::DcotlWithCounters>();
        check::<stm_backends::v32::TwoPlsfWithCounters>();
        check::<stm_backends::v32::MultiverseWithCounters>();
    }
}
