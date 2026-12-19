//! Inject a physical snapshot into the next store on this test thread. The
//! generated store still owns the layout and all accesses use its typed API.
//! This lets a test reach the last generation without billions of allocations.
use std::{cell::Cell, marker::PhantomData};
use stm::{Backend, Fault};

thread_local! {
    static INITIAL: Cell<Option<Vec<u32>>> = const { Cell::new(None) };
}

pub struct Fixture<B>(PhantomData<B>);

pub fn from_snapshot<const N: usize, T>(snapshot: [u32; N], create: impl FnOnce() -> T) -> T {
    INITIAL.with(|slot| assert!(slot.replace(Some(snapshot.to_vec())).is_none()));
    let db = create();
    INITIAL.with(|slot| assert!(slot.take().is_none(), "expected exactly one call to init"));
    db
}

impl<B: Backend> Backend for Fixture<B> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;
    fn init<const N: usize>(_initial: [u32; N]) -> Self::Store<N> {
        let cells = INITIAL
            .with(Cell::take)
            .expect("only construct a fixture via from_snapshot");
        B::init(cells.try_into().expect("wrong snapshot size"))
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
