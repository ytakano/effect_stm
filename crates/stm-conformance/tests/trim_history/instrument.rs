//! Observe the actual backend, including its provisional loads. Number
//! cells by initialization order so that traces do not contain pointers.
use super::*;
use crate::schedule::emit;
use std::{
    cell::Cell,
    marker::PhantomData,
    ops::Deref,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
};
use stm_spi::{Backend, SegmentGuard};

thread_local! {
    static FORGET_VIEW: Cell<bool> = const { Cell::new(false) };
    static RECLAIMED: Cell<Option<Vec<u8>>> = const { Cell::new(None) };
    static NEXT: Cell<u8> = const { Cell::new(0) };
    static LAST: Cell<Option<[u8; MAX - N]>> = const { Cell::new(None) };
    static FAULT: Cell<Option<Action>> = const { Cell::new(None) };
    static FIRST_RETIRED: Cell<bool> = const { Cell::new(false) };
    static SLOT: Cell<usize> = const { Cell::new(usize::MAX) };
}

pub(super) fn reset() {
    NEXT.set(0);
}

pub(super) fn reclaim(run: impl FnOnce()) -> Vec<u8> {
    RECLAIMED.set(Some(Vec::new()));
    run();
    RECLAIMED.take().unwrap()
}

pub(super) fn forget_next_view() {
    FORGET_VIEW.set(true);
}

pub(super) fn last() -> [u8; MAX - N] {
    LAST.get().unwrap()
}

pub(super) fn request(action: Action, scheme: Scheme, run: impl FnOnce() -> Report) {
    LAST.set(None);
    SLOT.set(scheme.metadata());
    FAULT.set(Some(action));
    FIRST_RETIRED.set(action.trim());
    emit(Mark::Invoke);
    let report = run();
    FAULT.set(None);
    FIRST_RETIRED.set(false);
    // The manager releases its lock after SPI cleanup. For immediate
    // retirement the first destructor witnesses this transition instead.
    if action.management() && LAST.get().is_some() {
        emit(Mark::Released);
    }
    emit(Mark::Returned(report));
}

pub(super) struct Recorder;

impl stm_backends::model::Observer for Recorder {
    fn step(step: Step) {
        emit(Mark::Spi(Event::Atomic(step)));
    }
}

pub(super) struct Observed<B>(PhantomData<B>);

impl<B: Backend> Backend for Observed<B> {
    const ID: &'static str = B::ID;
    type Store<const S: usize> = B::Store<S>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const S: usize, const R: usize, const W: usize> = B::Tx<'a, S, R, W>;

    fn init<const S: usize>(initial: [u32; S]) -> B::Store<S> {
        B::init(initial)
    }

    fn into_values<const S: usize>(store: B::Store<S>) -> [u32; S] {
        B::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> B::Scratch<R, W> {
        B::scratch()
    }

    fn begin<'a, const S: usize, const R: usize, const W: usize>(
        store: &'a B::Store<S>,
        scratch: &'a mut B::Scratch<R, W>,
    ) -> Result<B::Tx<'a, S, R, W>, Fault> {
        B::begin(store, scratch)
    }
}

pub(super) struct Tagged<C> {
    value: Option<C>,
    id: u8,
    address: AtomicUsize,
}

impl<C> Tagged<C> {
    fn identity(&self) -> u8 {
        let addr = std::ptr::from_ref(self).addr();
        let original = self.address.compare_exchange(0, addr, SeqCst, SeqCst);
        if original.is_err_and(|old| old != addr) {
            u8::MAX
        } else {
            self.id
        }
    }
}

impl<C> Drop for Tagged<C> {
    fn drop(&mut self) {
        if let Some(value) = self.value.take() {
            if FIRST_RETIRED.replace(false) {
                // The real cell is still alive. Probe the released table,
                // saved generation and full retirement charge before drop.
                emit(Mark::Retiring);
            }
            drop(value);
            if let Some(mut tags) = RECLAIMED.take() {
                tags.push(self.identity());
                RECLAIMED.set(Some(tags));
            }
            emit(Mark::Dropped(self.identity()));
        }
    }
}

pub(super) struct View<G>(G);

pub(super) struct ViewCell<T>(T);

impl<C, T: Deref<Target = Tagged<C>>> Deref for ViewCell<T> {
    type Target = C;

    fn deref(&self) -> &C {
        // Only consuming paths take the value, after all borrows end.
        self.0.value.as_ref().unwrap()
    }
}

impl<C, G: SegmentGuard<Tagged<C>>> SegmentGuard<C> for View<G> {
    type Cell<'a>
        = ViewCell<G::Cell<'a>>
    where
        Self: 'a,
        C: 'a;

    fn cell(&self, offset: usize) -> Option<Self::Cell<'_>> {
        self.0.cell(offset).map(ViewCell)
    }
}

pub(super) struct Live<T>(T);

impl<B: SegmentedBackend> SegmentedBackend for Observed<B> {
    type Cell = Tagged<B::Cell>;

    fn init_cell(value: u32) -> Self::Cell {
        let id = NEXT.get().saturating_add(1);
        NEXT.set(id);
        Tagged {
            value: Some(B::init_cell(value)),
            id,
            address: AtomicUsize::new(0),
        }
    }

    fn into_value(mut cell: Self::Cell) -> u32 {
        B::into_value(cell.value.take().unwrap())
    }

    type SegmentTx<
        'a,
        const S: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Self::Cell>,
    > = Live<B::SegmentTx<'a, S, R, W, View<G>>>;

    fn begin_with_segments<
        'a,
        const S: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Self::Cell>,
    >(
        store: &'a B::Store<S>,
        scratch: &'a mut B::Scratch<R, W>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, S, R, W, G>, Fault> {
        // Isolate a forgotten table registration from backend locks and
        // participant state. Only the maintenance rejection test uses this.
        if FORGET_VIEW.replace(false) {
            std::mem::forget(guard);
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        // Inspect identity only. All contents are accessed through SPI.
        let mut ids = std::array::from_fn(|i| guard.cell(i).map_or(0, |cell| cell.identity()));
        if guard.cell(MAX - N).is_some() {
            ids.fill(u8::MAX);
        }
        LAST.set(Some(ids));
        emit(Mark::Acquired(ids));
        let tx = B::begin_with_segments(store, scratch, View(guard));
        emit(Mark::Spi(Event::Began(
            tx.as_ref().map(|_| ()).map_err(|f| *f),
        )));
        tx.map(Live)
    }
}

impl<B: stm_spi::Rebase> stm_spi::Rebase for Observed<B> {
    fn rebase<const N: usize>(store: &mut B::Store<N>) -> Result<(), stm::RebaseError> {
        B::rebase(store)
    }
}

// These six backends check and reset per-cell metadata independently.
// Forward each tagged cell without copying or moving its wrapped value.
impl<B: stm_spi::SegmentedRebase> stm_spi::SegmentedRebase for Observed<B> {
    fn fixed_word<const N: usize>(store: &mut B::Store<N>, slot: usize) -> Option<u32> {
        B::fixed_word(store, slot)
    }

    fn check_segment(cells: &[Self::Cell], prepared: bool) -> Result<(), stm::RebaseError> {
        for cell in cells {
            let value = cell.value.as_ref().ok_or(stm::RebaseError::Mismatch)?;
            B::check_segment(std::slice::from_ref(value), prepared)?;
        }
        Ok(())
    }

    fn reset_segment(cells: &mut [Self::Cell]) {
        for cell in cells {
            B::reset_segment(cell.value.as_mut_slice());
        }
    }
}

impl<T: Attempt> Attempt for Live<T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        emit(Mark::Spi(Event::Read(slot)));
        let result = self.0.read(slot);
        emit(Mark::Spi(Event::ReadOut(result)));
        result
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        emit(Mark::Spi(Event::Write(slot, value)));
        let result = if FAULT.get() == Some(TrimWriteFault) && slot == SLOT.get() {
            Err(Fault::WriteFull)
        } else {
            self.0.write(slot, value)
        };
        emit(Mark::Spi(Event::Wrote(result)));
        result
    }

    fn commit(self) -> Result<(), Fault> {
        emit(Mark::Spi(Event::Commit));
        let result = if matches!(FAULT.get(), Some(TrimCommitFault | Publish(true))) {
            self.0.abort();
            Err(Fault::Conflict(ConflictReason::Validation))
        } else {
            self.0.commit()
        };
        emit(Mark::Spi(Event::Committed(result)));
        result
    }

    fn abort(self) {
        emit(Mark::Spi(Event::Abort));
        self.0.abort();
        emit(Mark::Spi(Event::Aborted));
    }
}
