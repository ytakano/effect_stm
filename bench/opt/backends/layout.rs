//! Host-only layout probe for the VW4 stm-backends integration tests.
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU32, AtomicU64};
use stm_backends::{GlobalLock, Norec, NorecWide, Tl2, Tl2Wide};
use stm_spi::SegmentedBackend;

// Match stm-bench/src/input.rs (private-inc), two workers.
const N: usize = 1024;
const STRIDE: usize = N / 32;
const LINE: usize = 64;

#[repr(align(64))]
struct Line<T>(T);

#[repr(C)]
struct Padded<M, C, const SIZE: usize> {
    shared: Line<M>,
    cells: [C; SIZE],
}

fn sizes<B: SegmentedBackend, M, const SIZE: usize>() -> bool {
    let base = size_of::<B::Store<SIZE>>();
    let shared_only = size_of::<Padded<M, B::Cell, SIZE>>();
    let all = size_of::<Padded<M, Line<B::Cell>, SIZE>>();
    // The three baseline store types contain one word and a dense array.
    assert_eq!(base, size_of::<M>() + SIZE * size_of::<B::Cell>());
    assert_eq!(shared_only, LINE + SIZE * size_of::<B::Cell>());
    assert_eq!(all, LINE * (1 + SIZE));
    assert!(all * 10 > base * 11);
    println!(
        "{} N={SIZE} base={base} shared_only={shared_only} all={all}",
        B::ID
    );
    shared_only * 10 <= base * 11
}

fn check<B: SegmentedBackend, M>(offsets: fn(usize) -> Option<(usize, Option<usize>)>) {
    let small_fits = sizes::<B, M, 64>();
    assert!(sizes::<B, M, 256>());
    assert!(sizes::<B, M, 1024>());
    let scratch = [
        size_of::<B::Scratch<8, 4>>(),
        size_of::<B::Scratch<16, 8>>(),
        size_of::<B::Scratch<17, 8>>(),
    ];
    let first = offsets(0).unwrap();
    let second = offsets(STRIDE).unwrap();
    let start = |(value, lock): (usize, Option<usize>)| value.min(lock.unwrap_or(value));
    let width = size_of::<B::Cell>();
    let a = start(first);
    let b = start(second);
    assert_eq!(b - a, STRIDE * width);
    // With no inter-field padding, the shared word occupies the complement.
    let shared = if a == 0 {
        N * width
    } else {
        assert_eq!(a, size_of::<M>());
        0
    };
    let mut shared_with_first = false;
    for base in (0..LINE).step_by(align_of::<B::Store<N>>()) {
        let line = |offset| (base + offset) / LINE;
        assert!(line(a + width - 1) < line(b));
        shared_with_first |= line(shared) == line(a) || line(shared) == line(a + width - 1);
        assert_ne!(line(shared), line(b));
        assert_ne!(line(shared), line(b + width - 1));
    }
    println!(
        "slots={first:?}/{second:?} shared={shared} possible_overlap={shared_with_first} scratch={scratch:?}"
    );
    // The shared word is already separate from both private slots.
    assert!(!shared_with_first);
    assert_eq!(small_fits, B::ID == "tl2-bounded-64");
}

#[test]
fn private_increment_geometry_and_padded_store_budget() {
    check::<GlobalLock, AtomicU32>(GlobalLock::cell_offsets::<N>);
    check::<Tl2, AtomicU32>(Tl2::cell_offsets::<N>);
    check::<Tl2Wide, AtomicU64>(Tl2Wide::cell_offsets::<N>);
    check::<Norec, AtomicU32>(Norec::cell_offsets::<N>);
    check::<NorecWide, AtomicU64>(NorecWide::cell_offsets::<N>);
}
