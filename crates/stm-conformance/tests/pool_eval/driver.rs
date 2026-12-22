//! Invoke the same DSL with a private owner so tests can inspect all cells.
use super::oracle::{Image, MAX, Op, State};
use crate::images::pool_eval::{self as dsl, fixture};
use stm::{ConflictReason, Fault, Policy, SegmentedReport, segmented::SegmentedPolicy};
use stm_host::spi::PoolStore;
use stm_spi::{Attempt, BeginError, SegmentedBackend, SegmentedStore};

pub type Db<B, M, const N: usize> = PoolStore<B, N, 4, 64, dsl::Node, M>;
pub type Context<B> = dsl::Context<B, 34, 15>;

pub trait Driver: SegmentedPolicy + Sized + Sync {
    fn call<B: SegmentedBackend, const N: usize, const R: usize, const W: usize>(
        db: &Db<B, Self, N>,
        cx: &mut dsl::Context<B, R, W>,
        handle: usize,
        op: Op,
        policy: Policy,
    ) -> SegmentedReport<u32>;
}

macro_rules! driver {
    ($m:ty) => {
        impl Driver for $m {
            fn call<B: SegmentedBackend, const N: usize, const R: usize, const W: usize>(
                db: &Db<B, Self, N>,
                cx: &mut dsl::Context<B, R, W>,
                handle: usize,
                op: Op,
                policy: Policy,
            ) -> SegmentedReport<u32> {
                let p = fixture::pool_for_worker(db, handle);
                match op {
                    Op::Init => fixture::init(db, p).unwrap().run(cx, policy),
                    Op::Push(0, id) => fixture::push0(db, p, id).unwrap().run(cx, policy),
                    Op::Pop(0) => fixture::pop0(db, p).unwrap().run(cx, policy),
                    Op::Push(1, id) => fixture::push1(db, p, id).unwrap().run(cx, policy),
                    Op::Pop(1) => fixture::pop1(db, p).unwrap().run(cx, policy),
                    Op::Push(2, id) => fixture::push2(db, p, id).unwrap().run(cx, policy),
                    Op::Pop(2) => fixture::pop2(db, p).unwrap().run(cx, policy),
                    Op::Push(3, id) => fixture::push3(db, p, id).unwrap().run(cx, policy),
                    Op::Pop(3) => fixture::pop3(db, p).unwrap().run(cx, policy),
                    Op::Push(4, id) => fixture::push4(db, p, id).unwrap().run(cx, policy),
                    Op::Pop(4) => fixture::pop4(db, p).unwrap().run(cx, policy),
                    Op::Push(5, id) => fixture::push5(db, p, id).unwrap().run(cx, policy),
                    Op::Pop(5) => fixture::pop5(db, p).unwrap().run(cx, policy),
                    Op::Push(6, id) => fixture::push6(db, p, id).unwrap().run(cx, policy),
                    Op::Pop(6) => fixture::pop6(db, p).unwrap().run(cx, policy),
                    Op::Peek => fixture::peek(db, p).unwrap().run(cx, policy),
                    _ => unreachable!(),
                }
            }
        }
    };
}
driver!(stm::FreeList);
driver!(stm::Indexed);
driver!(stm::Bitmap);
driver!(stm::WorkerFreeList<7>);
driver!(stm::HierarchicalBitmap);

pub fn set_bytes(state: &mut State, at: usize, bytes: u64) {
    state.header[at] = bytes as u32;
    state.header[at + 1] = (bytes >> 32) as u32;
}

pub fn fixture<B: SegmentedBackend, M: Driver, const N: usize>(k: usize) -> (Db<B, M, N>, State) {
    let mut state = State::new(M::POLICY, k);
    assert_eq!(state.fixed(), N);
    let base = size_of::<Db<B, M, N>>()
        + 4 * (size_of::<Vec<B::Cell>>() + 2 * size_of::<usize>() + size_of::<Vec<u32>>());
    let per = state.width() * size_of::<B::Cell>() + 64 * size_of::<u32>();
    let budget = (base + 4 * per) as u64;
    set_bytes(&mut state, 7, (base + k * per) as u64);
    set_bytes(&mut state, 11, budget);
    let db = Db::<B, M, N>::try_new([0; N], k, budget).unwrap();
    (db, state)
}

// Quiescent only. Read small windows, advancing a deferred clock on the
// first encounter with an earlier writer at the same tick.
pub fn snapshot<B: SegmentedBackend, M: Driver, const N: usize>(
    db: &Db<B, M, N>,
    state: &State,
) -> Image {
    let len = N + state.k * state.width();
    let mut image = [0; MAX];
    let mut scratch = B::scratch::<65, 0>();
    for (i, window) in image[..len].chunks_mut(64).enumerate() {
        let mut read = || {
            let mut tx = db.begin(&mut scratch).map_err(|e| match e {
                BeginError::Fault(f) => f,
                BeginError::Poisoned => panic!("poisoned owner"),
            })?;
            for (j, v) in window.iter_mut().enumerate() {
                match tx.read(64 * i + j) {
                    Ok(value) => *v = value,
                    Err(f) => {
                        tx.abort();
                        return Err(f);
                    }
                }
            }
            tx.commit()
        };
        match read() {
            Err(Fault::Conflict(ConflictReason::Read))
                if B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-") =>
            {
                read().unwrap()
            }
            r => r.unwrap(),
        }
    }
    let mut tx = db.begin(&mut scratch).unwrap();
    assert_eq!(tx.read(len), Err(Fault::OutOfBounds));
    tx.abort();
    image
}
