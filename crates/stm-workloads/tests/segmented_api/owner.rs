//! A deliberately busy external owner. No transaction can start, so the
//! binding and retry tests need neither shared cells nor a backend crate.

use std::{cell::Cell, marker::PhantomData};
use stm::{
    Attempt, Backend, ConflictReason, Error, Fault, PoolOwner, SegmentedPolicy, SegmentedPool,
    WorkerFreeList,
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
    base: Cell<usize>,
    headers: Cell<usize>,
    pub ids: Cell<usize>,
    pub attempts: Cell<usize>,
    shape: PhantomData<P>,
}

impl<P> Owner<P> {
    pub fn new(base: usize) -> Self {
        Self {
            base: Cell::new(base),
            headers: Cell::new(0),
            ids: Cell::new(0),
            attempts: Cell::new(0),
            shape: PhantomData,
        }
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
        self.attempts.set(self.attempts.get() + 1);
        Err(BeginError::Fault(Fault::Conflict(ConflictReason::Begin)))
    }
}

impl<P> PoolOwner for Owner<P> {
    type Pool = P;
    fn owner_id(&self) -> usize {
        self.ids.set(self.ids.get() + 1);
        self as *const Self as usize
    }
    fn header_base(&self) -> usize {
        self.headers.set(self.headers.get() + 1);
        self.base.get()
    }
}

#[test]
fn ordinary_owner_requires_no_shape_trait() {
    fn old<O: PoolOwner>(db: &O) -> Result<usize, Error> {
        db.pool().bind(db)
    }
    let db = Owner::<()>::new(42);
    assert_eq!(old(&db), Ok(42));
    assert_eq!(size_of_val(&db.tvar(4).unwrap()), 2 * size_of::<usize>());
}

#[test]
fn worker_binding_checks_identity_and_relative_index() {
    type Shape<M> = SegmentedPool<3, 1, 1, M>;
    fn bind<M: SegmentedPolicy>(
        db: &Owner<Shape<M>>,
        worker: usize,
    ) -> Result<(usize, usize), Error> {
        db.pool_for_worker(worker).bind_worker(db)
    }
    type Three = Owner<Shape<WorkerFreeList<3>>>;
    let base = usize::MAX / 2;
    let db = Three::new(base);
    for worker in [0, 1, 2, 3, usize::MAX - 1, usize::MAX] {
        assert_eq!(bind(&db, worker), Ok((base, worker % 3)));
    }
    let invalid = Three::new(usize::MAX);
    assert_eq!(
        db.pool_for_worker(2).bind_worker(&invalid),
        Err(Error::ForeignStore)
    );
    assert_eq!(invalid.headers.get(), 0);
    assert_eq!(bind(&invalid, 2), Err(Error::OutOfBounds));
    assert_eq!(
        bind(&Three::new(usize::MAX - 14), 0),
        Err(Error::OutOfBounds)
    );
    for bad in [base + 1, base - 3] {
        db.base.set(base);
        let handle = db.pool();
        db.base.set(bad);
        assert_eq!(handle.bind_worker(&db), Err(Error::OutOfBounds));
    }
    assert_eq!(
        bind(&Owner::<Shape<WorkerFreeList<0>>>::new(3), usize::MAX),
        Err(Error::OutOfBounds)
    );
    assert_eq!(
        bind(&Owner::<Shape<WorkerFreeList<4>>>::new(3), 0),
        Err(Error::OutOfBounds)
    );
}
