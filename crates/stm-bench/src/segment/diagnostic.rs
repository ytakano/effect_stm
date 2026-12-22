//! Worker-local SPI counts for diagnostic builds. Attribute a conflict to
//! a slot only when that exact read or write returned the conflict.
use super::*;
use std::{cell::Cell, marker::PhantomData};
use stm::{Attempt, Counters, Fault, segmented::header, spi::SegmentGuard};

#[derive(Default, Serialize, Copy, Clone)]
pub(super) struct Stats {
    read_slots: u64,
    write_slots: u64,
    head_accesses: u64,
    head_conflicts: u64,
    free_accesses: u64,
    free_conflicts: u64,
}
thread_local! { static TOTALS:Cell<Stats>=Cell::default(); }
pub(super) fn take() -> Stats {
    TOTALS.take()
}

pub(super) struct Probe<B>(PhantomData<B>);
pub(super) struct Tx<T> {
    inner: T,
    segmented: bool,
    reads: u32,
    writes: u32,
}
impl<T> Tx<T> {
    fn new(inner: T, segmented: bool) -> Self {
        Self {
            inner,
            segmented,
            reads: 0,
            writes: 0,
        }
    }
    fn record<U>(&mut self, slot: usize, read: bool, result: Result<U, Fault>) -> Result<U, Fault> {
        let bit = 1u32 << slot;
        let mut stats = TOTALS.get();
        let conflict = u64::from(matches!(result, Err(Fault::Conflict(_))));
        if slot == if self.segmented { header::HEAD } else { 10 } {
            stats.head_accesses += 1;
            stats.head_conflicts += conflict;
        } else if self.segmented && slot == header::FREE {
            stats.free_accesses += 1;
            stats.free_conflicts += conflict;
        }
        if result.is_ok() {
            if read && (self.reads | self.writes) & bit == 0 {
                self.reads |= bit;
                stats.read_slots += 1;
            } else if !read && self.writes & bit == 0 {
                self.writes |= bit;
                stats.write_slots += 1;
            }
        }
        TOTALS.set(stats);
        result
    }
}
impl<T: Attempt> Attempt for Tx<T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let result = self.inner.read(slot);
        self.record(slot, true, result)
    }
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        let result = self.inner.write(slot, value);
        self.record(slot, false, result)
    }
    fn abort(self) {
        self.inner.abort()
    }
    fn commit(self) -> Result<(), Fault> {
        self.inner.commit()
    }
}
impl<B: Backend> Backend for Probe<B> {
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
    fn take_counters<const R: usize, const W: usize>(
        cx: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        B::take_counters(cx)
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        B::begin(store, cx).map(|tx| Tx::new(tx, false))
    }
}
impl<B: SegmentedBackend> SegmentedBackend for Probe<B> {
    type Cell = B::Cell;
    fn init_cell(value: u32) -> Self::Cell {
        B::init_cell(value)
    }
    fn into_value(cell: Self::Cell) -> u32 {
        B::into_value(cell)
    }
    type SegmentTx<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Self::Cell>,
    > = Tx<B::SegmentTx<'a, N, R, W, G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Self::Cell>,
    >(
        store: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        B::begin_with_segments(store, cx, guard).map(|tx| Tx::new(tx, true))
    }
}
