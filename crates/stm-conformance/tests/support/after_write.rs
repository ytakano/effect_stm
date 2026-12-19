//! This wrapper changes only the response to a successful buffered write.
//! The underlying transaction must still discard the entry on abort.
use std::{
    cell::{Cell, RefCell},
    marker::PhantomData,
};
use stm::{Attempt, Backend, Fault};

thread_local! {
    static WRITES:RefCell<Vec<usize>> = const {RefCell::new(Vec::new())};
    static INJECT:Cell<Option<(usize,Fault)>> = const {Cell::new(None)};
}

pub fn arm(failure: Option<(usize, Fault)>) {
    assert!(
        INJECT.replace(failure).is_none(),
        "previous injection was not reached"
    );
    WRITES.set(Vec::new());
}

pub fn observed() -> Vec<usize> {
    assert!(
        INJECT.get().is_none(),
        "requested buffered write was not reached"
    );
    WRITES.take()
}

pub struct AfterWrite<B>(PhantomData<B>);
pub struct Tx<T>(T);
impl<B: Backend> Backend for AfterWrite<B> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<B::Tx<'a, N, R, W>>;
    fn init<const N: usize>(cells: [u32; N]) -> Self::Store<N> {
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
        B::begin(store, scratch).map(Tx)
    }
}

impl<T: Attempt> Attempt for Tx<T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.0.read(slot)
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.0.write(slot, value)?;
        let seen = WRITES.with_borrow_mut(|ops| {
            ops.push(slot);
            ops.len()
        });
        if let Some((index, fault)) = INJECT.get()
            && index == seen
        {
            INJECT.set(None);
            return Err(fault);
        }
        Ok(())
    }
    fn abort(self) {
        self.0.abort()
    }
    fn commit(self) -> Result<(), Fault> {
        self.0.commit()
    }
}
