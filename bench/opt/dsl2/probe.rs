//! Measure the two array transactions in isolation between debugger markers.
#![forbid(unsafe_code)]

use loops::{Context, Stm, fill8, sum8};
use std::hint::black_box;
use stm::{Backend, Error, Policy, Report};
#[cfg(version32)]
use stm_backends::v32::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
#[cfg(not(version32))]
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
use stm_backends::{DcotlWide, DctlWide, MultiverseWide, NorecWide, Tl2Wide, TwoPlsfWide};
#[cfg(explicit_layout)]
use stm_workloads::explicit::loops;
#[cfg(not(explicit_layout))]
use stm_workloads::loops;

#[inline(never)]
fn marker() {
    black_box(());
}

type State<B> = (Stm<B, 1024>, Context<B, 17, 8>);

#[inline(never)]
fn sum<B: Backend>((db, cx): &mut State<B>, budget: u32) -> Report<u32> {
    #[cfg(typed_layout)]
    let array = db.values().slice::<8>(black_box(8)).unwrap();
    #[cfg(not(typed_layout))]
    let array = db.array(black_box(8)).unwrap();
    let call = sum8::bind(db, array).unwrap();
    call.run(
        cx,
        Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(black_box(budget)),
    )
}

#[inline(never)]
fn fill<B: Backend>((db, cx): &mut State<B>, budget: u32) -> Report<u32> {
    #[cfg(typed_layout)]
    let array = db.values().slice::<8>(black_box(8)).unwrap();
    #[cfg(not(typed_layout))]
    let array = db.array(black_box(8)).unwrap();
    let call = fill8::bind(db, array, black_box(10)).unwrap();
    call.run(
        cx,
        Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(black_box(budget)),
    )
}

fn check(report: Report<u32>, result: Result<u32, Error>) {
    assert_eq!(
        black_box(report),
        Report {
            result,
            attempts: 1,
            conflicts: 0
        }
    );
}

#[inline(never)]
fn probe<B: Backend>() {
    println!("{}", B::ID);
    #[cfg(typed_layout)]
    let db = Stm::<B>::with_layout(loops::Layout::fixed(black_box([1; 1024]))).unwrap();
    #[cfg(not(typed_layout))]
    let db = Stm::new(black_box([1; 1024]));
    let mut state = (db, Context::new());
    marker();
    check(sum::<B>(&mut state, sum8::K - 1), Err(Error::Budget));
    marker();
    check(fill::<B>(&mut state, fill8::K - 1), Err(Error::Budget));
    marker();
    // The previous aborted fill must have left the array untouched.
    check(sum::<B>(&mut state, sum8::K), Ok(8));
    marker();
    check(fill::<B>(&mut state, fill8::K), Ok(8));
    marker();
    let mut expected = [1; 1024];
    expected[8..16].copy_from_slice(&[10, 11, 12, 13, 14, 15, 16, 17]);
    assert_eq!(state.0.into_values(), expected);
}

#[inline(never)]
fn warm_stack() {
    black_box(&mut [0_u8; 1024 * 1024]);
}

fn main() {
    warm_stack();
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
