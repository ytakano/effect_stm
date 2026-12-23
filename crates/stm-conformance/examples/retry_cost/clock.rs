//! Latency pass only. Timestamp outside STM and capture the first begin
//! even if the operation has to retry a backend conflict.
use std::{cell::Cell, marker::PhantomData, time::Instant};
use stm::{Attempt, AttemptLog, Backend, Fault};

thread_local! {
    static COMMIT: Cell<Option<Instant>> = const { Cell::new(None) };
    static FIRST: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub fn committed() -> Instant {
    COMMIT.take().unwrap()
}
pub fn arm_clock() {
    FIRST.set(None);
}
pub fn started() -> Instant {
    FIRST.take().unwrap()
}

pub struct Timed<B>(PhantomData<B>);
pub struct Tx<A>(A, bool);

impl<B: Backend> Backend for Timed<B> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<B::Tx<'a, N, R, W>>;
    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        B::init(initial)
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
        if FIRST.get().is_none() {
            FIRST.set(Some(Instant::now()));
        }
        B::begin(store, scratch).map(|tx| Tx(tx, false))
    }
}

impl<A: Attempt> Attempt for Tx<A> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.0.read(slot)
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.0.write(slot, value)?;
        self.1 = true;
        Ok(())
    }
    fn commit(self) -> Result<(), Fault> {
        self.0.commit()?;
        if self.1 {
            COMMIT.set(Some(Instant::now()));
        }
        Ok(())
    }
    fn abort(self) {
        self.0.abort()
    }
}

impl<A: AttemptLog> AttemptLog for Tx<A> {
    fn read_count(&self) -> usize {
        self.0.read_count()
    }
    fn write_count(&self) -> usize {
        self.0.write_count()
    }
    fn access(&self) -> Option<&(impl stm::AttemptAccess + ?Sized)> {
        self.0.access()
    }
}
