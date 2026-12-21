//! A deliberately busy external owner. No transaction can start, so the
//! binding and retry tests need neither shared cells nor a backend crate.

use std::{cell::Cell, marker::PhantomData, rc::Rc};
use stm::{
    Attempt, Backend, ConflictReason, Fault, PoolOwner, SegmentedPool,
    segmented::{Factory, LayoutOwner},
    spi::{BeginError, SegmentGuard, SegmentedBackend, SegmentedStore},
};

pub enum Busy {}

impl Attempt for Busy {
    fn read(&mut self, _: usize) -> Result<u32, Fault> {
        match *self {}
    }
    fn write(&mut self, _: usize, _: u32) -> Result<(), Fault> {
        match *self {}
    }
    fn commit(self) -> Result<(), Fault> {
        match self {}
    }
    fn abort(self) {
        match self {}
    }
}

impl Backend for Busy {
    const ID: &'static str = "busy";
    type Store<const N: usize> = ([u32; N], u8);
    type Scratch<const R: usize, const W: usize> = ();
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Busy;
    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        (initial, 0)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        store.0
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {}
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        _: &'a Self::Store<N>,
        _: &'a mut Self::Scratch<R, W>,
    ) -> Result<Busy, Fault> {
        Err(Fault::Conflict(ConflictReason::Begin))
    }
}

impl SegmentedBackend for Busy {
    type Cell = u32;
    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<u32>> = Busy;
    fn init_cell(v: u32) -> u32 {
        v
    }
    fn into_value(v: u32) -> u32 {
        v
    }
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<u32>,
    >(
        _: &'a Self::Store<N>,
        _: &'a mut Self::Scratch<R, W>,
        _: G,
    ) -> Result<Busy, Fault> {
        Err(Fault::Conflict(ConflictReason::Begin))
    }
}

pub struct Owner<P> {
    base: usize,
    counts: Rc<Counts>,
    shape: PhantomData<P>,
}

#[derive(Default)]
pub struct Counts {
    pub headers: Cell<usize>,
    pub ids: Cell<usize>,
    pub attempts: Cell<usize>,
}

#[derive(Clone)]
pub struct Probe {
    base: usize,
    pub counts: Rc<Counts>,
}

impl Probe {
    pub fn new(base: usize) -> Self {
        Self {
            base,
            counts: Rc::default(),
        }
    }
}

impl<const N: usize, P> LayoutOwner<N> for Owner<P> {
    type Factory = Probe;
}

impl<const N: usize, const S: usize, const L: u32, T, M> Factory<Busy, N, S, L, T, M> for Probe {
    type Owner = Owner<SegmentedPool<S, L, M, T>>;
    type Error = stm::Error;
    const INVALID_SHAPE: stm::Error = stm::Error::OutOfBounds;
    fn build(self, _initial: [u32; N], _: usize, _: u64) -> Result<Self::Owner, Self::Error> {
        Ok(Owner {
            base: self.base,
            counts: self.counts,
            shape: PhantomData,
        })
    }
}

impl<P> SegmentedStore for Owner<P> {
    type Backend = Busy;
    type Tx<'a, const R: usize, const W: usize>
        = Busy
    where
        Self: 'a;
    fn begin<'a, const R: usize, const W: usize>(
        &'a self,
        _: &'a mut <Busy as Backend>::Scratch<R, W>,
    ) -> Result<Busy, BeginError> {
        self.counts.attempts.set(self.counts.attempts.get() + 1);
        Err(BeginError::Fault(Fault::Conflict(ConflictReason::Begin)))
    }
}

impl<P> PoolOwner for Owner<P> {
    type Pool = P;
    fn owner_id(&self) -> usize {
        self.counts.ids.set(self.counts.ids.get() + 1);
        self as *const Self as usize
    }
    fn header_base(&self) -> usize {
        self.counts.headers.set(self.counts.headers.get() + 1);
        self.base
    }
}
