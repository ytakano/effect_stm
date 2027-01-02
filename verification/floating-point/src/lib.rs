//! Freestanding boundary replay. The startup code calls one case at a time
//! on a freshly painted stack, recording the deepest changed byte.
#![no_std]
#![forbid(unsafe_code)]

use core::hint::black_box;
use stm::{Backend, Policy};
use stm_backends::GlobalLock;
#[cfg(feature = "version32")]
use stm_backends::v32::{Dcotl, Dctl, Multiverse, Norec, Tl2, TwoPlsf};
#[cfg(not(feature = "version32"))]
use stm_backends::{Dcotl, Dctl, Multiverse, Norec, Tl2, TwoPlsf};
use stm_workloads::calibration;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

macro_rules! emit {
    ([$($defs:tt)*] [$($direct:tt)*] [$($shared:tt)*] $($body:tt)*) => {
        stm::stm_module! { pub mod direct { $($defs)* $($direct)* $($body)* } }
        stm::stm_module! { pub mod shared { $($defs)* pub shared { dummy: u32 = 0 } $($shared)* $($body)* } }
    };
    ([$($defs:tt)*] $($body:tt)*) => {
        emit! { [$($defs)*] [] [] $($body)* }
    };
}

include!("../../../crates/stm-conformance/tests/floating_point/vectors.rs");
mod literals {
    include!("../../../crates/stm-conformance/tests/floating_point/literal_cases.rs");
}

// Supply every operand and opcode at run time, including the residual
// (1 + d) * (1 - d) - 1, so that the target actually rounds each step.
#[inline(never)]
fn boundaries() -> u64 {
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let mut arithmetic = 0u32;
    let mut comparisons = 0u32;
    let mut valid = true;
    macro_rules! stores {
        ($suite:ident, $db:ident, $table:ident, $cx:ident, $scratch:ident) => {
            use $suite::{direct, shared};
            let $db =
                direct::Stm::<GlobalLock>::with_layout(direct::Layout::fixed([0u32])).unwrap();
            let $table = shared::Stm::<GlobalLock>::new().unwrap();
            let mut $cx = direct::Context::<_, 0, 0>::new();
            let mut $scratch = shared::Context::<GlobalLock>::new();
        };
    }
    macro_rules! replay {
        ($suite:ident, $ty:ident) => {{
            stores!($suite, db, table, cx, scratch);
            $suite::arithmetic(|op, a, b, want| {
                let (op, x, y) = black_box((op, $ty::from_bits(a), $ty::from_bits(b)));
                let d = direct::calculate::bind(&db, op, x, y)
                    .unwrap()
                    .run(&mut cx, policy);
                let s = shared::calculate::bind(&table, op, x, y)
                    .unwrap()
                    .run_metered(&mut scratch, policy);
                valid &= d.result.map($ty::to_bits) == Ok(want)
                    && s.result.map($ty::to_bits) == Ok(want);
                arithmetic += 1;
            });
            $suite::comparisons(|a, b, want| {
                let (x, y) = black_box(($ty::from_bits(a), $ty::from_bits(b)));
                let d = direct::compare::bind(&db, x, y)
                    .unwrap()
                    .run(&mut cx, policy);
                let s = shared::compare::bind(&table, x, y)
                    .unwrap()
                    .run_metered(&mut scratch, policy);
                valid &= flags!(d.result.unwrap()) == want && flags!(s.result.unwrap()) == want;
                comparisons += 1;
            });
        }};
    }
    replay!(single, f32);
    replay!(double, f64);
    stores!(literals, db, table, cx, scratch);
    for (i, want) in literals::EXPECTED.into_iter().enumerate() {
        let i = black_box(i as u32);
        let d = direct::constants::bind(&db, i)
            .unwrap()
            .run(&mut cx, policy)
            .result
            .unwrap();
        let s = shared::constants::bind(&table, i)
            .unwrap()
            .run(&mut scratch, policy)
            .result
            .unwrap();
        valid &= (d.x.to_bits(), d.y.to_bits()) == want && (s.x.to_bits(), s.y.to_bits()) == want;
    }
    if valid {
        pack(arithmetic, comparisons)
    } else {
        0
    }
}

fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

#[inline(never)]
fn worker<B: Backend>() -> u64 {
    use calibration::*;
    let policy = Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    let mut valid = true;
    let bits = |r: Reading| (r.signal.to_bits(), r.total.to_bits());
    for want in [
        (1u32, 1u64),
        (0x8000_0000, 0x8000_0000_0000_0000),
        (0x7f80_002a, 0xfff0_1234_0000_0001),
        (0xffc0_002a, 0x7ff8_3210_0000_0002),
    ] {
        let (x, y) = black_box(want);
        let r = record::bind(&db, 0, f32::from_bits(x), f64::from_bits(y))
            .unwrap()
            .run(&mut cx, policy);
        valid &= r.result.map(bits) == Ok(want);
    }
    let r = last_total::bind(&db).unwrap().run(&mut cx, policy);
    valid &= r.result.map(f64::to_bits) == Ok(0xfff0_1234_0000_0001);
    let r = correct::bind(&db, 0, black_box(1.0), black_box(-0.0))
        .unwrap()
        .run_metered(&mut cx, policy);
    let nan = (0x7fc0_0000, 0x7ff8_0000_0000_0000);
    valid &= r.result.map(bits) == Ok(nan);
    valid &= bits(db.into_values().samples[0]) == nan;
    if valid {
        pack(size_of::<Stm<B>>() as u32, size_of::<Context<B>>() as u32)
    } else {
        0
    }
}

extern "C" fn probe(case: u32) -> u64 {
    match case {
        0 => boundaries(),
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

// Keep a single function pointer. The linker checks its size and exposes
// the address to the bootstrap without an unsafe Rust export attribute.
#[used]
pub static PROBE: extern "C" fn(u32) -> u64 = probe;
