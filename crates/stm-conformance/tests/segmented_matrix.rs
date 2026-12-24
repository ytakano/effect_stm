//! Generated transactions on real stores, compared to a separate stack model.
#![forbid(unsafe_code)]
#[path = "segmented/locks.rs"]
mod locks;
#[path = "segmented_matrix/model.rs"]
mod model;
#[path = "segmented_matrix/trim.rs"]
mod trim;
#[path = "segmented_matrix/trim_words.rs"]
mod trim_words;
include!("segmented_matrix/program.rs");

use model::*;
use stack::Pair;
use stm::{Error, Policy, PoolOwner, SegmentedError, SegmentedReport, segmented::SegmentedPolicy};
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
use stm_host::{CancelCause, GrowthError, SizedManager, spi::PoolStore};
use stm_spi::{
    Attempt, Backend, ConflictReason, Fault, SegmentedBackend, SegmentedRebase, SegmentedStore,
};

type Db<B, M> = PoolStore<B, FIXED, 3, 2, stack::Node, M>;
type Context<B> = stack::Context<B, 32, 32>;

enum Auxiliary {
    Remember(bool),
    Probe(u32),
}

trait Driver: SegmentedPolicy + Sized {
    const SCHEME: Scheme;
    fn call<B: SegmentedBackend, const R: usize, const W: usize>(
        db: &Db<B, Self>,
        cx: &mut stack::Context<B, R, W>,
        worker: usize,
        op: Op,
        policy: Policy,
    ) -> SegmentedReport<u32>;
    fn auxiliary<B: SegmentedBackend>(
        db: &Db<B, Self>,
        cx: &mut Context<B>,
        op: Auxiliary,
    ) -> SegmentedReport<u32>;
}

macro_rules! driver {
    ($m:ty,$scheme:ident) => {
        impl Driver for $m {
            const SCHEME: Scheme = Scheme::$scheme;
            fn auxiliary<B: SegmentedBackend>(
                db: &Db<B, Self>,
                cx: &mut Context<B>,
                op: Auxiliary,
            ) -> SegmentedReport<u32> {
                let p = stack::fixture::pool_for_worker(db, usize::MAX);
                match op {
                    Auxiliary::Remember(cancel) => stack::fixture::remember(db, p, cancel)
                        .unwrap()
                        .run(cx, policy()),
                    Auxiliary::Probe(mode) => stack::fixture::probe(db, p, mode)
                        .unwrap()
                        .run(cx, policy()),
                }
            }
            fn call<B: SegmentedBackend, const R: usize, const W: usize>(
                db: &Db<B, Self>,
                cx: &mut stack::Context<B, R, W>,
                worker: usize,
                op: Op,
                policy: Policy,
            ) -> SegmentedReport<u32> {
                let p = stack::fixture::pool_for_worker(db, worker);
                match op {
                    Op::Push(x) => stack::fixture::push(db, p, x).unwrap().run(cx, policy),
                    Op::Pop(twice) => stack::fixture::pop(db, p, twice).unwrap().run(cx, policy),
                    Op::Replace(x, cancel) => stack::fixture::replace(db, p, x, cancel)
                        .unwrap()
                        .run(cx, policy),
                    Op::Stale => stack::fixture::stale(db, p).unwrap().run(cx, policy),
                    Op::Refill(x, release) => stack::fixture::refill(db, p, x, release)
                        .unwrap()
                        .run(cx, policy),
                }
            }
        }
    };
}
driver!(stm::FreeList, List);
driver!(stm::Indexed, Index);
driver!(stm::Bitmap, Bits);
driver!(stm::HierarchicalBitmap, Hierarchy);
driver!(stm::WorkerFreeList<4>, Workers);

fn policy() -> Policy {
    Policy::max_attempts(2).unwrap()
}

fn snapshot<B: SegmentedBackend, M: Driver>(db: &Db<B, M>, n: usize) -> Image {
    let mut seen = [0; MAX];
    let mut scratch = B::scratch::<MAX, 0>();
    // An independent DCTL reader can conflict once on the last writer's
    // tick. Its new snapshot then advances past that committed write.
    for attempt in 1..=2 {
        let retry = attempt == 1 && (B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-"));
        let mut tx = match db.begin(&mut scratch) {
            Err(stm_spi::BeginError::Fault(Fault::Conflict(ConflictReason::Read))) if retry => {
                continue;
            }
            result => result.unwrap(),
        };
        let observed = (0..n).try_for_each(|slot| tx.read(slot).map(|v| seen[slot] = v));
        if retry && observed == Err(Fault::Conflict(ConflictReason::Read)) {
            tx.abort();
            continue;
        }
        observed.unwrap();
        tx.commit().unwrap();
        break;
    }
    let mut probe = db.begin(&mut scratch).unwrap();
    assert_eq!(probe.read(n), Err(Fault::OutOfBounds));
    probe.abort();
    seen
}

fn check<B: SegmentedBackend, M: Driver>(db: &Db<B, M>, state: &State) {
    let seen = snapshot(db, state.len());
    assert_eq!(seen, state.image(), "{} {:?}", B::ID, M::SCHEME);
    state.check_chain(&seen);
    let info = db.storage_info().unwrap();
    assert_eq!(
        (info.published, info.high_water, info.retiring_bytes),
        (state.k, state.high_water, 0)
    );
}

fn request<B: SegmentedBackend, M: Driver>(
    db: &Db<B, M>,
    cx: &mut Context<B>,
    state: &mut State,
    op: Op,
    worker: usize,
) -> Result<u32, SegmentedError> {
    let expected = state.apply(op, worker, db.owner_id());
    let report = M::call(db, cx, worker, op, policy());
    assert_eq!(
        (report.result, report.attempts, report.conflicts),
        (expected, 1, 0),
        "{} {:?} {op:?} worker={worker}",
        B::ID,
        M::SCHEME
    );
    check(db, state);
    report.result
}

fn grow<B: SegmentedBackend, M: Driver>(
    db: &Db<B, M>,
    cx: &mut Context<B>,
    state: &mut State,
    err: SegmentedError,
) {
    let mut manager = SizedManager::<B, 32, 32>::new(policy()).unwrap();
    for cancel in [true, false] {
        let r = db.reserve(err, &mut manager);
        assert_eq!((r.attempts, r.conflicts), (1, 0));
        let right = r.result.unwrap().unwrap();
        state.epoch += 1;
        state.reserved = true;
        check(db, state);
        let busy = db.reserve(err, &mut manager);
        assert_eq!(
            (busy.result.unwrap_err(), busy.attempts, busy.conflicts),
            (GrowthError::InProgress, 1, 0)
        );
        let ready = right.prepare(&mut manager).unwrap();
        check(db, state);
        if cancel {
            let r = ready.cancel(&mut manager);
            assert_eq!(
                (r.cause, r.attempts, r.conflicts),
                (CancelCause::Requested, 1, 0)
            );
            r.result.unwrap();
            state.reserved = false;
        } else {
            // Move F after preparation. Indexed now spans the old/new bands.
            if state.k == 1 {
                request(db, cx, state, Op::Pop(false), usize::MAX).unwrap();
                let no_growth = db.reserve(err, &mut manager);
                assert_eq!((no_growth.attempts, no_growth.conflicts), (1, 0));
                assert!(no_growth.result.unwrap().is_none());
                check(db, state);
            }
            let mut reader = B::scratch::<1, 0>();
            let held = db.begin(&mut reader).unwrap();
            let published = ready.publish(&mut manager);
            held.abort();
            let published = if let Some(last) = locks::reader_conflict::<B>() {
                assert_eq!((published.attempts, published.conflicts), (2, 2));
                let failure = published.result.unwrap_err();
                assert_eq!(failure.error, GrowthError::Stm(Error::RetryLimit { last }));
                state.next_table_generation += 2;
                check(db, state);
                failure.prepared.publish(&mut manager)
            } else {
                published
            };
            assert_eq!((published.attempts, published.conflicts), (1, 0));
            published.result.unwrap();
            state.publish();
        }
        check(db, state);
    }
}

fn fixture<B: SegmentedBackend, M: Driver>(k: usize) -> (Db<B, M>, State) {
    let segment = (M::SCHEME.width() * size_of::<B::Cell>()) as u64;
    let fixed = size_of::<Db<B, M>>()
        + 3 * (size_of::<Vec<B::Cell>>() + 2 * size_of::<usize>() + size_of::<Vec<u32>>());
    let budget = fixed as u64 + 3 * (segment + HISTORY);
    for h in 0..=3 {
        for p in 0..=h {
            let used = fixed as u64 + h as u64 * HISTORY + p as u64 * segment;
            assert_eq!(Db::<B, M>::budget_for_state(h, p, false), Some(used));
            let total = used + segment + u64::from(h == p) * HISTORY;
            assert_eq!(
                Db::<B, M>::budget_for_state(h, p, true),
                (p < 3).then_some(total)
            );
        }
    }
    let state = State::new(M::SCHEME, k, budget, segment);
    let db = Db::<B, M>::try_new([0; FIXED], k, budget).unwrap();
    assert_eq!(db.header_base(), M::SCHEME.base());
    check(&db, &state);
    (db, state)
}

fn exercise<B: SegmentedBackend, M: Driver>(
    seed: u32,
    maintenance: fn(&mut Db<B, M>),
) -> Option<stm::Counters> {
    let (mut db, mut state) = fixture::<B, M>(0);
    let mut cx = Context::new();
    let mut rng = seed + 1;
    for i in 0..1000 {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        let x = Pair {
            first: rng,
            second: !rng,
        };
        let worker = if i % 7 == 0 { usize::MAX } else { rng as usize };
        let op = match i {
            // Fail on K=0, and then after free + one successful put on K=1.
            0..=2 | 4..=6 | 9..=10 | 13..=14 => Op::Push(x),
            3 => Op::Refill(x, true),
            7 | 8 | 11 | 12 => Op::Replace(x, i % 2 == 1),
            15 => Op::Stale,
            16 => Op::Pop(true),
            _ => match rng.rotate_left(11) % 10 {
                0 | 1 => Op::Push(x),
                2..=4 => Op::Pop(false),
                5 => Op::Pop(true),
                6 => Op::Stale,
                7 => Op::Refill(x, rng & 1 == 1),
                _ => Op::Replace(x, rng & 1 == 0),
            },
        };
        let result = request(&db, &mut cx, &mut state, op, worker);
        if let Err(err @ SegmentedError::PoolExhausted { .. }) = result {
            if state.k < 3 {
                grow(&db, &mut cx, &mut state, err);
            } else if i == 14 {
                let mut m = SizedManager::<B, 32, 32>::new(policy()).unwrap();
                let r = db.reserve(err, &mut m);
                assert_eq!(
                    (r.result.unwrap_err(), r.attempts, r.conflicts),
                    (GrowthError::Capacity, 1, 0)
                );
                check(&db, &state);
            }
        }
        if matches!(i, 0 | 3 | 10 | 499 | 998) {
            let id = db.owner_id();
            maintenance(&mut db);
            assert_eq!(id, db.owner_id());
            check(&db, &state);
        }
    }
    assert_eq!(state.k, 3);
    assert_eq!(state.epoch, 6);
    let (fixed, segments) = db.into_values().unwrap();
    let expected = state.image();
    assert_eq!(fixed, expected[..FIXED]);
    assert_eq!(segments.collect::<Vec<_>>(), expected[FIXED..state.len()]);
    cx.take_counters()
}

fn rebase<B: SegmentedRebase, M: Driver>(db: &mut Db<B, M>) {
    db.rebase().unwrap();
    assert!(db.resume_growth().unwrap().is_none());
}

fn sequences<B: SegmentedBackend, M: Driver>(maintenance: fn(&mut Db<B, M>)) {
    boundaries::<B, M>();
    let seeds = 100;
    eprintln!("{} {:?} seeds=0..{seeds} requests=1000", B::ID, M::SCHEME);
    for seed in 0..seeds {
        assert_eq!(exercise::<B, M>(seed, maintenance), None);
    }
}

fn diagnostics<B: SegmentedRebase, M: Driver>() {
    let expected = exercise::<B, M>(0, |_| {}).unwrap();
    assert!(expected.cas_attempts.unwrap() > 0);
    assert!(expected.scanned_entries.unwrap() > 0);
    assert!(expected.validations.is_some());
    assert_eq!(exercise::<B, M>(0, rebase), Some(expected));
}

macro_rules! matrix {
    ($name:ident,$m:ty) => {
        #[test]
        fn $name() {
            sequences::<GlobalLock, $m>(|_| {});
            sequences::<stm_backends::SsStm, $m>(rebase);
            sequences::<Tl2, $m>(rebase);
            sequences::<Norec, $m>(rebase);
            sequences::<Dctl, $m>(rebase);
            sequences::<Dcotl, $m>(rebase);
            sequences::<TwoPlsf, $m>(rebase);
            sequences::<Multiverse, $m>(rebase);
            diagnostics::<stm_backends::SsStmWithCounters, $m>();
            diagnostics::<stm_backends::Tl2WithCounters, $m>();
            diagnostics::<stm_backends::NorecWithCounters, $m>();
            diagnostics::<stm_backends::DctlWithCounters, $m>();
            diagnostics::<stm_backends::DcotlWithCounters, $m>();
            diagnostics::<stm_backends::TwoPlsfWithCounters, $m>();
            diagnostics::<stm_backends::MultiverseWithCounters, $m>();
            #[cfg(feature = "version32")]
            {
                sequences::<stm_backends::v32::SsStm, $m>(rebase);
                sequences::<stm_backends::v32::Tl2, $m>(rebase);
                sequences::<stm_backends::v32::Norec, $m>(rebase);
                sequences::<stm_backends::v32::Dctl, $m>(rebase);
                sequences::<stm_backends::v32::Dcotl, $m>(rebase);
                sequences::<stm_backends::v32::TwoPlsf, $m>(rebase);
                sequences::<stm_backends::v32::Multiverse, $m>(rebase);
                diagnostics::<stm_backends::v32::SsStmWithCounters, $m>();
                diagnostics::<stm_backends::v32::Tl2WithCounters, $m>();
                diagnostics::<stm_backends::v32::NorecWithCounters, $m>();
                diagnostics::<stm_backends::v32::DctlWithCounters, $m>();
                diagnostics::<stm_backends::v32::DcotlWithCounters, $m>();
                diagnostics::<stm_backends::v32::TwoPlsfWithCounters, $m>();
                diagnostics::<stm_backends::v32::MultiverseWithCounters, $m>();
            }
        }
    };
}
matrix!(free_list, stm::FreeList);
matrix!(indexed, stm::Indexed);
matrix!(bitmap, stm::Bitmap);
matrix!(hierarchical, stm::HierarchicalBitmap);
matrix!(workers, stm::WorkerFreeList<4>);

// Corrupt one committed word in a fixture only. A snapshot by a distinct
// reader also resolves any DCTL same-tick conflict before the next call.
fn inject<B: SegmentedBackend, M: Driver>(db: &Db<B, M>, slot: usize, word: u32) {
    let mut scratch = B::scratch::<1, 1>();
    let mut tx = db.begin(&mut scratch).unwrap();
    tx.write(slot, word).unwrap();
    tx.commit().unwrap();
}

fn boundaries<B: SegmentedBackend, M: Driver>() {
    use SegmentedError::Stm;
    let (db, mut state) = fixture::<B, M>(1);
    let mut cx = Context::new();
    let x = Pair {
        first: 1,
        second: 2,
    };
    for (slot, word, op, error) in [
        (
            FIXED,
            (u32::MAX >> 3) * 2,
            Op::Push(x),
            Error::GenerationExhausted,
        ),
        (M::SCHEME.base(), 11, Op::Pop(false), Error::InvalidRef),
    ] {
        inject(&db, slot, word);
        let mut corrupted = state.image();
        corrupted[slot] = word;
        assert_eq!(snapshot(&db, state.len()), corrupted);
        let r = M::call(&db, &mut cx, 0, op, policy());
        assert_eq!((r.result, r.attempts, r.conflicts), (Err(Stm(error)), 1, 0));
        assert_eq!(snapshot(&db, state.len()), corrupted);
        inject(&db, slot, 0);
        check(&db, &state);
    }
    // Reuse the exact same short log on a legal early-exit path.
    macro_rules! short_log {
        ($r:literal, $w:literal, $reason:ident) => {{
            let mut small = stack::Context::<B, $r, $w>::new();
            for (op, reason) in [
                (Op::Push(x), Error::$reason),
                (Op::Pop(false), Error::WouldBlock),
            ] {
                let r = M::call(&db, &mut small, 0, op, policy());
                assert_eq!(
                    (r.result, r.attempts, r.conflicts),
                    (Err(Stm(reason)), 1, 0)
                );
                check(&db, &state);
            }
        }};
    }
    short_log!(4, 32, ReadFull);
    short_log!(32, 3, WriteFull);
    let r = M::call(
        &db,
        &mut cx,
        0,
        Op::Push(x),
        policy().with_instruction_budget(12),
    );
    assert_eq!(
        (r.result, r.attempts, r.conflicts),
        (Err(Stm(Error::Budget)), 1, 0)
    );
    check(&db, &state);
    request(&db, &mut cx, &mut state, Op::Push(x), 0).unwrap();
    let shortage = request(&db, &mut cx, &mut state, Op::Refill(x, false), 0).unwrap_err();
    assert_eq!(
        shortage,
        SegmentedError::PoolExhausted {
            owner: db.owner_id(),
            required: 2
        }
    );
    request(&db, &mut cx, &mut state, Op::Pop(false), 1).unwrap();
    let mut manager = SizedManager::<B, 32, 32>::new(policy()).unwrap();
    let r = db.reserve(shortage, &mut manager);
    assert_eq!((r.attempts, r.conflicts), (1, 0));
    assert!(r.result.unwrap().is_none());
    check(&db, &state);
    let (other, _) = fixture::<B, M>(3);
    let foreign = other.reserve(shortage, &mut manager);
    assert_eq!(
        (
            foreign.result.unwrap_err(),
            foreign.attempts,
            foreign.conflicts
        ),
        (GrowthError::ForeignStore, 0, 0)
    );
    let budget = Db::<B, M>::budget_for(1).unwrap() - 1;
    let low = Db::<B, M>::try_new([0; FIXED], 0, budget).unwrap();
    let before = snapshot(&low, FIXED);
    let err = M::call(&low, &mut cx, 0, Op::Push(x), policy())
        .result
        .unwrap_err();
    let refused = low.reserve(err, &mut manager);
    assert_eq!(
        (
            refused.result.unwrap_err(),
            refused.attempts,
            refused.conflicts
        ),
        (GrowthError::ByteBudget, 1, 0)
    );
    assert_eq!(snapshot(&low, FIXED), before);
}

include!("segmented_matrix/words.rs");

#[test]
fn empty_and_revive_each_level_at_word_boundaries() {
    macro_rules! run {
        ($m:ty,$width:expr) => {{
            type Store = PoolStore<GlobalLock, 14, 1025, 1, words::Node, $m>;
            for n in [1usize, 31, 32, 33, 1024, 1025] {
                let db = Store::try_new([0; 14], n - 1, u64::MAX).unwrap();
                let mut cx = words::Context::<GlobalLock, 64, 16>::new();
                let mut take = || {
                    words::fixture::take(&db, words::fixture::pool(&db))
                        .unwrap()
                        .run(&mut cx, policy())
                };
                for _ in 1..n {
                    assert_eq!(take().result, Ok(1));
                }
                let err = take().result.unwrap_err();
                assert_eq!(
                    err,
                    SegmentedError::PoolExhausted {
                        owner: db.owner_id(),
                        required: 1
                    }
                );
                let mut m = SizedManager::<GlobalLock, 32, 32>::new(policy()).unwrap();
                let ready = db
                    .reserve(err, &mut m)
                    .result
                    .unwrap()
                    .unwrap()
                    .prepare(&mut m)
                    .unwrap();
                ready.publish(&mut m).result.unwrap();
                assert_eq!(take().result, Ok(1));
                assert_eq!(take().result, Err(err));
                let r = words::fixture::give(&db, words::fixture::pool(&db))
                    .unwrap()
                    .run(&mut cx, policy());
                assert_eq!(r.result, Ok(2));
                let (fixed, cells) = db.into_values().unwrap();
                assert_eq!(fixed[3..5], [1, n as u32]);
                let mut expected = vec![0; n * $width];
                for i in 0..n {
                    expected[i * $width] = if i + 1 == n { 2 } else { 3 };
                    if i > 0 {
                        expected[i * $width + 2] = 2048 + i as u32;
                    }
                }
                // The only free bit identifies the last published node.
                for level in 0..($width - 3) {
                    let bit = (n - 1) / 32usize.pow(level as u32);
                    let owner = bit / 32 * 32usize.pow(level as u32 + 1);
                    expected[owner * $width + 3 + level] = 1 << (bit % 32);
                }
                assert_eq!(cells.collect::<Vec<_>>(), expected);
            }
        }};
    }
    run!(stm::Bitmap, 4);
    run!(stm::HierarchicalBitmap, 6);
}

#[test]
fn full_bitmap_scan_on_real_segments_requires_both_exact_log_capacities() {
    type Store = PoolStore<GlobalLock, 14, 1025, 1, words::Node, stm::Bitmap>;
    const LAST: usize = 14 + 1024 * 4;
    const LEN: usize = LAST + 4;
    let db = Store::try_new([0; 14], 1025, u64::MAX).unwrap();
    let mut exact = words::Context::<GlobalLock, 39, 6>::new();
    let take = || words::fixture::take(&db, words::fixture::pool(&db)).unwrap();
    for _ in 0..1024 {
        assert_eq!(take().run(&mut exact, policy()).result, Ok(1));
    }
    // Read in small batches so the observer does not need a 4,114-entry log.
    let snapshot = || {
        let mut values = Vec::new();
        let mut scratch = GlobalLock::scratch::<33, 0>();
        for start in (0..LEN).step_by(32) {
            let mut tx = db.begin(&mut scratch).unwrap();
            for slot in start..(start + 32).min(LEN) {
                values.push(tx.read(slot).unwrap());
            }
            tx.commit().unwrap();
        }
        values
    };
    let before = snapshot();
    let check_failure = |report: SegmentedReport<u32>, reason| {
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (Err(SegmentedError::Stm(reason)), 1, 0)
        );
        assert_eq!(snapshot(), before);
    };
    check_failure(
        take().run(&mut words::Context::<GlobalLock, 38, 6>::new(), policy()),
        Error::ReadFull,
    );
    check_failure(
        take().run(&mut words::Context::<GlobalLock, 39, 5>::new(), policy()),
        Error::WriteFull,
    );
    let r = take().run(&mut exact, policy());
    assert_eq!((r.result, r.attempts, r.conflicts), (Ok(1), 1, 0));
    let mut expected = before;
    expected[LAST..].copy_from_slice(&[3, 0, 2048 + 1024, 0]);
    expected[0] = 2048 + 1025;
    expected[3] = 0;
    assert_eq!(snapshot(), expected);
}

stm_fixtures::stm_module! {
    pub mod ends {
        pub transaction one(p: SegmentedPool<1, 1, u32>) -> u32 {
            let a=alloc(p);
            free(p,a);
            1
        }

        pub transaction three(p: SegmentedPool<3, 1, u32>) -> u32 {
            let a=alloc(p);
            write(p.root,a);
            1
        }
    }
}

#[test]
fn one_or_all_lists_use_the_full_worker_number() {
    use stm::WorkerFreeList;
    let db =
        PoolStore::<GlobalLock, 14, 1, 1, u32, WorkerFreeList<1>>::try_new([0; 14], 1, u64::MAX)
            .unwrap();
    let mut cx = ends::Context::<GlobalLock, 16, 16>::new();
    let r = ends::fixture::one(&db, ends::fixture::pool_for_worker(&db, usize::MAX))
        .unwrap()
        .run(&mut cx, policy());
    assert_eq!(r.result, Ok(1));
    let (fixed, cells) = db.into_values().unwrap();
    assert_eq!(fixed[2..5], [1, 1, 1]);
    assert_eq!(cells.collect::<Vec<_>>(), [2, 0]);

    for worker in [0, 1, 2, (usize::MAX / 2) + 1, usize::MAX] {
        let db = PoolStore::<GlobalLock, 16, 3, 1, u32, WorkerFreeList<3>>::try_new(
            [0; 16],
            3,
            u64::MAX,
        )
        .unwrap();
        let r = ends::fixture::three(&db, ends::fixture::pool_for_worker(&db, worker))
            .unwrap()
            .run(&mut cx, policy());
        assert_eq!(r.result, Ok(1));
        let (fixed, _) = db.into_values().unwrap();
        assert_eq!(fixed[0], 5 + (worker % 3) as u32);
        assert_eq!(fixed[[2, 14, 15][worker % 3]], 0);
    }
}
