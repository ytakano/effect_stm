//! Single-threaded host probe. The debugger observes the gaps between markers.
#![forbid(unsafe_code)]

use std::hint::black_box;
use stm::{Backend, Policy};
#[cfg(version32)]
use stm_backends::v32::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
#[cfg(not(version32))]
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
use stm_backends::{DcotlWide, DctlWide, MultiverseWide, NorecWide, Tl2Wide, TwoPlsfWide};
use stm_spi::SegmentedBackend;
#[cfg(not(explicit_layout))]
use stm_workloads::bank;
#[cfg(explicit_layout)]
use stm_workloads::explicit::bank;

#[inline(never)]
fn marker() {
    black_box(());
}

type State<B> = (bank::Stm<B, 1024>, bank::Context<B, 16, 8>);

#[inline(never)]
fn initialize<B: Backend>() -> State<B> {
    (
        bank::Stm::<B>::with_layout(bank::Layout::fixed::<u32, 1024>(black_box([1; 1024])))
            .unwrap(),
        bank::Context::new(),
    )
}

#[inline(never)]
fn execute<B: Backend>((db, cx): &mut State<B>) {
    let transfer = bank::transfer::bind(
        db,
        db.values().at(0).unwrap(),
        db.values().at(1).unwrap(),
        1,
    )
    .unwrap();
    assert_eq!(
        black_box(transfer.run(cx, Policy::max_attempts(1).unwrap())).result,
        Ok(0)
    );
}

fn layout<B: Backend, T>(kind: &str) {
    println!("{},{kind},{},{}", B::ID, size_of::<T>(), align_of::<T>());
}

fn worker<B: Backend, const R: usize, const W: usize>() {
    layout::<B, B::Scratch<R, W>>(&format!("scratch_{R}_{W}"));
    layout::<B, bank::Context<B, R, W>>(&format!("context_{R}_{W}"));
    layout::<B, B::Tx<'static, 1024, R, W>>(&format!("tx1024_{R}_{W}"));
}

fn probe<B: SegmentedBackend>() {
    layout::<B, B::Store<64>>("store64");
    layout::<B, B::Store<256>>("store256");
    layout::<B, B::Store<1024>>("store1024");
    layout::<B, B::Cell>("segment_cell");
    worker::<B, 8, 4>();
    worker::<B, 16, 8>();
    worker::<B, 17, 8>();

    marker();
    let mut state = initialize::<B>();
    marker();
    execute::<B>(&mut state);
    marker();
    let mut expected = [1; 1024];
    expected[..2].copy_from_slice(&[0, 2]);
    assert_eq!(state.0.into_values(), expected);
}

#[inline(never)]
fn warm_stack() {
    black_box(&mut [0_u8; 1024 * 1024]);
}

fn main() {
    warm_stack();
    println!("backend,type,bytes,alignment");
    probe::<GlobalLock>();
    probe::<Tl2>();
    probe::<Tl2Wide>();
    probe::<Norec>();
    probe::<NorecWide>();
    probe::<Dctl>();
    probe::<DctlWide>();
    probe::<Dcotl>();
    probe::<DcotlWide>();
    probe::<TwoPlsf>();
    probe::<TwoPlsfWide>();
    probe::<Multiverse>();
    probe::<MultiverseWide>();
}
