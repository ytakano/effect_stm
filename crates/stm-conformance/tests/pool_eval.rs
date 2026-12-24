//! I20: compare each result and the full physical image with independent
//! stacks. The driver uses the real backends and the production DSL source.
#![forbid(unsafe_code)]
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/pool_eval.rs");
}
#[path = "pool_eval/driver.rs"]
mod driver;
#[path = "segmented/locks.rs"]
mod locks;
#[path = "pool_eval/model.rs"]
mod oracle;

use driver::*;
use oracle::{Op::*, State};
use stm::{Error, Policy, PoolOwner, SegmentedError};
use stm_host::{GrowthError, SizedManager, Spare, TrimOutcome};
use stm_spi::{Attempt, SegmentedBackend, SegmentedStore};

fn policy() -> Policy {
    Policy::max_attempts(8).unwrap().with_instruction_budget(87)
}

fn sequences<B: SegmentedBackend, M: Driver, const N: usize>() {
    for seed in 0..100u32 {
        let (db, mut state) = fixture::<B, M, N>(4);
        let mut cx = Context::new();
        let mut rng = seed + 1;
        let initial = if seed % 2 == 0 { 127 } else { 251 };
        for i in 0..1000 {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let w = rng % 7;
            // Worker zero initializes all heads, emptying its preferred list.
            let (handle, op) = if i == 0 {
                (0, Init)
            } else if i <= initial {
                (0, Push((i - 1) % 7, i))
            } else if i == initial + 1 {
                (0, Push(0, i))
            } else {
                let op = match (rng >> 8) % 11 {
                    0 => Peek,
                    1..=5 => Push(w, i),
                    _ => Pop(w),
                };
                (w as usize, op)
            };
            let expected = state.apply(op, handle, db.owner_id());
            let report = M::call(&db, &mut cx, handle, op, policy());
            assert_eq!(
                (report.result, report.attempts, report.conflicts),
                (expected, 1, 0),
                "{} {:?} seed={seed} request={i} {op:?}",
                B::ID,
                M::POLICY
            );
            if i == initial {
                let image = snapshot(&db, &state);
                assert_eq!(image, state.image());
                assert_eq!(image[3], 255 - initial);
                if N == 20 {
                    assert_eq!(image[2], 0);
                }
            }
        }
        let expected = state.image();
        let (fixed, words) = db.into_values().unwrap();
        assert_eq!(fixed, expected[..N]);
        assert_eq!(
            words.collect::<Vec<_>>(),
            expected[N..N + 4 * state.width()],
            "{} {:?} seed={seed}",
            B::ID,
            M::POLICY
        );
    }
}

fn lifecycle<B: SegmentedBackend, M: Driver, const N: usize>() {
    let (db, mut state) = fixture::<B, M, N>(3);
    let mut cx = Context::new();
    let mut growth =
        SizedManager::<B, 76, 138>::new(policy().with_instruction_budget(548)).unwrap();
    let mut trim =
        Db::<B, M, N>::trim_manager::<532, 261>(policy().with_instruction_budget(9714), 4).unwrap();
    let bytes = (state.width() * size_of::<B::Cell>()) as u64;
    let full = Db::<B, M, N>::budget_for(4).unwrap();
    let check = |state: &State| {
        assert_eq!(
            snapshot(&db, state),
            state.image(),
            "{} {:?}",
            B::ID,
            M::POLICY
        )
    };
    let mut request = |state: &mut State, op| {
        let report = M::call(&db, &mut cx, 0, op, policy());
        assert_eq!(report.result, state.apply(op, 0, db.owner_id()), "{op:?}");
        report.result
    };
    request(&mut state, Init).unwrap();
    for id in 1..=191 {
        request(&mut state, Push(0, id)).unwrap();
    }
    check(&state);
    let mut old = 0;
    for cycle in 0..2 {
        let op = Push(0, 192 + cycle);
        let shortage = request(&mut state, op).unwrap_err();
        assert!(matches!(
            shortage,
            SegmentedError::PoolExhausted { required: 1, .. }
        ));
        check(&state);
        for cancel in [true, false] {
            let right = db.reserve(shortage, &mut growth).result.unwrap().unwrap();
            state.header[5] = 4;
            state.header[6] += 1;
            set_bytes(&mut state, 9, bytes + if cycle == 0 { 256 } else { 0 });
            check(&state);
            let prepared = right.prepare(&mut growth).unwrap();
            check(&state);
            if cancel {
                prepared.cancel(&mut growth).result.unwrap();
                state.header[5] = 0;
                set_bytes(&mut state, 9, 0);
                check(&state);
            } else {
                prepared.publish(&mut growth).result.unwrap();
            }
        }
        state.free.extend((192..256).rev());
        state.k = 4;
        state.header[5] = 0;
        state.header[13] += 1;
        set_bytes(&mut state, 7, full);
        set_bytes(&mut state, 9, 0);
        check(&state);
        request(&mut state, op).unwrap();
        check(&state);
        let head = N + 2;
        let current = state.image()[head];
        if cycle == 1 {
            assert_eq!(current, old + 512);
            // Reinstall the stale fourth-segment handle through the test SPI.
            let inject = |value| {
                let mut scratch = B::scratch::<1, 1>();
                let mut tx = db.begin(&mut scratch).unwrap();
                tx.write(head, value).unwrap();
                tx.commit().unwrap();
            };
            inject(old);
            let mut stale = state.image();
            stale[head] = old;
            assert_eq!(snapshot(&db, &state), stale);
            let r = M::call(&db, &mut cx, 0, Peek, policy());
            assert_eq!(r.result, Err(SegmentedError::Stm(Error::InvalidRef)));
            assert_eq!(snapshot(&db, &state), stale);
            inject(current);
            check(&state);
            assert_eq!(M::call(&db, &mut cx, 0, Peek, policy()).result, Ok(193));
            break;
        }
        old = current;
        assert_eq!(
            db.try_trim(&mut trim, Spare::None).result,
            Ok(TrimOutcome::InUse)
        );
        check(&state);
        request(&mut state, Pop(0)).unwrap();
        check(&state);
        let mut scratch = B::scratch::<1, 0>();
        let held = locks::reader_conflict::<B>()
            .is_none()
            .then(|| db.begin(&mut scratch).unwrap());
        let result = db.try_trim(&mut trim, Spare::None).result.unwrap();
        state.k = 3;
        state.header[13] += 1;
        state.free.clear();
        set_bytes(&mut state, 7, full - bytes);
        for (offset, node) in state.nodes[192..].iter_mut().enumerate() {
            assert_eq!(db.saved_generation(3, offset), Some(node.generation));
            let generation = node.generation;
            *node = Default::default();
            node.generation = generation;
        }
        let removed = TrimOutcome::Removed { id: 3, bytes };
        if let Some(held) = held {
            assert_eq!(result, TrimOutcome::Retired { id: 3, bytes });
            assert_eq!(db.storage_info().unwrap().retiring_bytes, bytes);
            assert_eq!(db.try_reclaim(), Err(GrowthError::InProgress));
            check(&state);
            held.abort();
            assert_eq!(db.try_reclaim(), Ok(Some(removed)));
        } else {
            assert_eq!(result, removed);
        }
        assert_eq!(db.try_reclaim(), Ok(None));
        assert_eq!(db.segment_address(3), None);
        let info = db.storage_info().unwrap();
        assert_eq!(
            (info.published, info.high_water, info.retiring_bytes),
            (3, 4, 0)
        );
        check(&state);
    }
}

// Reuse the failing context immediately for a read-only transaction. The
// committed image includes a head and free nodes, so each push reaches a
// management write before it runs out of resources.
macro_rules! faults {
    ($b:ty, $m:ty, $n:literal) => {{
        use images::pool_eval::{Context, fixture as call};
        let (db, mut state) = fixture::<$b, $m, $n>(4);
        let mut normal = Context::<$b, 34, 15>::new();
        for op in [Init, Push(0, 42)] {
            assert_eq!(
                <$m>::call(&db, &mut normal, 0, op, policy()).result,
                state.apply(op, 0, db.owner_id())
            );
        }
        let expected = state.image();
        assert_eq!(snapshot(&db, &state), expected);
        let duplicate = <$m>::call(&db, &mut normal, 0, Init, policy());
        assert_eq!(
            duplicate.result,
            Err(SegmentedError::Stm(Error::WouldBlock))
        );
        assert_eq!(snapshot(&db, &state), expected);
        macro_rules! failure {
            ($r:literal,$w:literal,$p:expr,$reason:ident) => {{
                let mut cx = Context::<$b, $r, $w>::new();
                let push = call::push0(&db, call::pool(&db), 43).unwrap();
                let result = push.run(&mut cx, $p);
                assert_eq!(
                    (result.result, result.attempts, result.conflicts),
                    (Err(SegmentedError::Stm(Error::$reason)), 1, 0)
                );
                assert_eq!(snapshot(&db, &state), expected);
                let r = call::peek(&db, call::pool(&db))
                    .unwrap()
                    .run(&mut cx, policy());
                assert_eq!((r.result, r.attempts, r.conflicts), (Ok(42), 1, 0));
                assert_eq!(snapshot(&db, &state), expected);
            }};
        }
        failure!(34, 3, policy(), WriteFull);
        failure!(7, 15, policy(), ReadFull);
        failure!(34, 15, policy().with_instruction_budget(50), Budget);
    }};
}
macro_rules! matrix {
    ($name:ident, $m:ty, $n:literal) => {
        #[test]
        fn $name() {
            fn run<B: SegmentedBackend>() {
                faults!(B, $m, $n);
                lifecycle::<B, $m, $n>();
                sequences::<B, $m, $n>();
            }
            run::<stm_backends::GlobalLock>();
            run::<stm_backends::SsStm>();
            run::<stm_backends::Tl2>();
            run::<stm_backends::Norec>();
            run::<stm_backends::Dctl>();
            run::<stm_backends::Dcotl>();
            run::<stm_backends::TwoPlsf>();
            run::<stm_backends::Multiverse>();
        }
    };
}
matrix!(free_list, stm::FreeList, 14);
matrix!(indexed, stm::Indexed, 14);
matrix!(workers, stm::WorkerFreeList<7>, 20);
matrix!(bitmap, stm::Bitmap, 14);
matrix!(hierarchy, stm::HierarchicalBitmap, 14);
