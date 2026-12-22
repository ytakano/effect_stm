//! Freestanding replay. Select one static trip count per release binary.
#![no_std]
#![forbid(unsafe_code)]

use core::hint::black_box;
use stm::{Backend, Error, Policy};
use stm_backends::GlobalLock;
#[cfg(not(wide))]
use stm_backends::{Dcotl, Dctl, Multiverse, Norec, Tl2, TwoPlsf};
#[cfg(wide)]
use stm_backends::{
    DcotlWide as Dcotl, DctlWide as Dctl, MultiverseWide as Multiverse, NorecWide as Norec,
    Tl2Wide as Tl2, TwoPlsfWide as TwoPlsf,
};
use stm_workloads::explicit::{batch, long};

#[cfg(short)]
use batch::mix64 as tx;
#[cfg(not(short))]
use batch::mix32768 as tx;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

fn pack(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

#[inline(never)]
fn dynamic() -> u64 {
    let db =
        long::Stm::<GlobalLock>::with_layout(long::Layout::fixed([7u32, 8, 9, 10, 11])).unwrap();
    let mut cx = long::Context::<_, 5, 5>::new();
    let mut call = |columns| {
        long::nested::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().at(4).unwrap(),
            2,
            black_box(columns),
            1,
        )
        .unwrap()
        .run(
            &mut cx,
            Policy::max_attempts(1)
                .unwrap()
                .with_instruction_budget(long::nested::K - 1),
        )
    };
    if call(5).result == Err(Error::OutOfBounds)
        && call(3).result == Ok(18)
        && db.into_values() == [10, 11, 9, 10, 24]
    {
        pack(tx::K, long::nested::K)
    } else {
        0
    }
}

#[inline(never)]
fn worker<B: Backend>() -> u64 {
    use batch::*;
    let mut cells = core::array::from_fn::<u32, 16, _>(|i| i as u32 + 1);
    let db = Stm::<B>::with_layout(Layout::fixed(black_box(cells))).unwrap();
    let mut cx = Context::<B, 16, 1>::new();
    let s = |i| db.values().at(i).unwrap();
    let mut run = |budget| {
        tx::bind(
            &db,
            s(0),
            s(1),
            s(2),
            s(3),
            s(4),
            s(5),
            s(6),
            s(7),
            s(8),
            s(9),
            s(10),
            s(11),
            s(12),
            s(13),
            s(14),
            s(15),
            black_box(65520),
            black_box(65520),
        )
        .unwrap()
        .run(
            &mut cx,
            Policy::max_attempts(1)
                .unwrap()
                .with_instruction_budget(budget),
        )
    };

    // The last operation is the return, after the tentative increment.
    let short = run(tx::K - 1);
    let full = run(tx::K);
    let expected = if cfg!(short) { 65458 } else { 4822 };
    cells[0] += 1 + (expected & 1);
    if short.result == Err(Error::Budget)
        && full.result == Ok(expected)
        && db.into_values() == cells
    {
        pack(
            size_of::<Stm<B, 16>>() as u32,
            size_of::<Context<B, 16, 1>>() as u32,
        )
    } else {
        0
    }
}

extern "C" fn probe(case: u32) -> u64 {
    match case {
        0 => dynamic(),
        1 => worker::<GlobalLock>(),
        2 => worker::<Tl2>(),
        3 => worker::<Dctl>(),
        4 => worker::<Dcotl>(),
        5 => worker::<TwoPlsf>(),
        6 => worker::<Multiverse>(),
        7 => worker::<Norec>(),
        _ => 0,
    }
}

#[used]
pub static PROBE: extern "C" fn(u32) -> u64 = probe;
