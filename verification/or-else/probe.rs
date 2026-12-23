//! One fixed store and one attempt per painted stack.
#![no_std]
#![forbid(unsafe_code)]

use core::hint::black_box;
use stm::{Backend, BranchWrites, Fault, Policy, containers::Failure};
use stm_backends::GlobalLock;
#[cfg(not(wide))]
use stm_backends::{Dcotl, Dctl, Multiverse, Norec, Tl2, TwoPlsf};
#[cfg(wide)]
use stm_backends::{
    DcotlWide as Dcotl, DctlWide as Dctl, MultiverseWide as Multiverse, NorecWide as Norec,
    Tl2Wide as Tl2, TwoPlsfWide as TwoPlsf,
};

include!("jobs.rs");
jobs!(jobs,);

use jobs::*;

#[cfg(choice)]
use jobs::choice as tx;
#[cfg(direct)]
use jobs::direct as tx;
#[cfg(nested)]
use jobs::nested as tx;
#[cfg(sequential)]
use jobs::sequential as tx;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[inline(never)]
fn worker<B: Backend>(scenario: u32) -> u64
where
    for<'a> B::Tx<'a, CELLS, READ_BOUND, WRITE_BOUND>: BranchWrites,
{
    let prefix = scenario >= 3;
    let left = scenario % 3 == 0;
    let right = scenario % 3 != 2;
    let db = Stm::<B>::with_initial(black_box(Initial {
        left,
        right,
        x: 7,
        y: 8,
        z: 9,
    }))
    .unwrap();
    let mut cx = Context::<B>::new();
    let sizes = ((size_of_val(&db) as u64) << 32) | size_of_val(&cx) as u64;
    let report = tx::bind(&db, black_box(prefix)).unwrap().run(
        &mut cx,
        Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(tx::K),
    );
    let values = db.into_values();
    let x = if prefix { 10 } else { 7 };
    let extra = if cfg!(any(nested, sequential)) {
        x + 9
    } else {
        0
    };
    let (result, expected) = match (left, right) {
        (true, _) => (Ok(1 + extra), [20, if prefix { 11 } else { 8 }, 21]),
        (false, true) => (Ok(2), [x, x + 9, 9]),
        (false, false) => (Err(Failure::Stm(Fault::WouldBlock)), [7, 8, 9]),
    };
    if report.result == result
        && report.attempts == 1
        && report.conflicts == 0
        && report.shortage.is_none()
        && (values.left, values.right) == (left, right)
        && [values.x, values.y, values.z] == expected
    {
        sizes
    } else {
        0
    }
}

extern "C" fn probe(case: u32) -> u64 {
    if case == 0 {
        return black_box(
            [tx::K, tx::TEMP_WORDS, tx::READ_BOUND, tx::WRITE_BOUND]
                .into_iter()
                .fold(0, |bits, value| {
                    (bits << 16) | u64::from(u16::try_from(value).unwrap())
                }),
        );
    }
    let scenario = (case - 1) / 7;
    match (case - 1) % 7 {
        0 => worker::<GlobalLock>(scenario),
        1 => worker::<Tl2>(scenario),
        2 => worker::<Dctl>(scenario),
        3 => worker::<Dcotl>(scenario),
        4 => worker::<TwoPlsf>(scenario),
        5 => worker::<Multiverse>(scenario),
        _ => worker::<Norec>(scenario),
    }
}

#[used]
pub static PROBE: extern "C" fn(u32) -> u64 = probe;
