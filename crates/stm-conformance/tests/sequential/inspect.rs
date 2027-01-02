//! Read all physical cells between sequential requests without adding
//! inspection handles to the generated API. Only this test owns a weak view
//! of the store. Each value is obtained through the real backend's read path.
use std::{
    any::Any,
    cell::RefCell,
    marker::PhantomData,
    sync::{Arc, Weak},
};
use stm::{Attempt, Backend, Fault};

thread_local! {
    static CURRENT: RefCell<Option<Weak<dyn Any + Send + Sync>>> = const { RefCell::new(None) };
}

pub struct Inspect<B>(PhantomData<B>);

impl<B: Backend> Backend for Inspect<B> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = Arc<B::Store<N>>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        let store = Arc::new(B::init(initial));
        CURRENT.set(Some(Arc::downgrade(&store) as Weak<dyn Any + Send + Sync>));
        store
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        B::into_values(Arc::into_inner(store).expect("inspection borrow outlived a request"))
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

impl<B: Backend> Inspect<B> {
    pub fn snapshot<const N: usize>() -> [u32; N] {
        Self::snapshot_with_clock_retry(false)
    }

    // A separate DCTL/DCOTL reader can encounter the last writer's current
    // timestamp. That conflict advances the clock, so one new begin suffices.
    pub fn snapshot_with_clock_retry<const N: usize>(retry: bool) -> [u32; N] {
        let store = CURRENT.with_borrow(|current| current.as_ref().unwrap().upgrade().unwrap());
        let store = store.downcast_ref::<B::Store<N>>().unwrap();
        let mut scratch = B::scratch::<1, 0>();
        std::array::from_fn(|slot| {
            let mut tx = B::begin::<N, 1, 0>(store, &mut scratch).unwrap();
            let value = match tx.read(slot) {
                Err(Fault::Conflict(stm::ConflictReason::Read)) if retry => {
                    tx.abort();
                    let mut next = B::begin::<N, 1, 0>(store, &mut scratch).unwrap();
                    let value = next.read(slot).unwrap();
                    next.commit().unwrap();
                    return value;
                }
                result => result.unwrap(),
            };
            tx.commit().unwrap();
            value
        })
    }
}
