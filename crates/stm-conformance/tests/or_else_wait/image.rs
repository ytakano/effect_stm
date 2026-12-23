//! Mirror the words returned on recovery, including node generations and links.
use std::{cell::RefCell, marker::PhantomData};
use stm::{Backend, Fault, segmented::header};
use stm_spi::{SegmentGuard, SegmentedBackend};

thread_local! {
    static IMAGE: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn take() -> Vec<u32> {
    IMAGE.take()
}

pub(super) struct Mirror<B, const EMPTY_FIXED: bool = false>(PhantomData<B>);

impl<B: Backend, const EMPTY_FIXED: bool> Backend for Mirror<B, EMPTY_FIXED> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;

    fn init<const N: usize>(mut words: [u32; N]) -> Self::Store<N> {
        if EMPTY_FIXED {
            // Shared lists normally have one fixed node per logical slot,
            // so Full hides the underlying pool exhaustion. Inject an empty
            // free list after the two three-word list headers for this test.
            assert_eq!(words[6 + header::FREE], 2);
            words[6 + header::FREE] = 0;
            words[6 + header::HEAD] = 0;
        }
        B::init(words)
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        let words = B::into_values(store);
        IMAGE.set(words.to_vec());
        words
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

impl<B: SegmentedBackend, const EMPTY_FIXED: bool> SegmentedBackend for Mirror<B, EMPTY_FIXED> {
    type Cell = B::Cell;
    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<B::Cell>> =
        B::SegmentTx<'a, N, R, W, G>;

    fn init_cell(value: u32) -> B::Cell {
        B::init_cell(value)
    }

    fn into_value(cell: B::Cell) -> u32 {
        let value = B::into_value(cell);
        IMAGE.with_borrow_mut(|words| words.push(value));
        value
    }

    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<B::Cell>,
    >(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        B::begin_with_segments(store, scratch, guard)
    }
}
