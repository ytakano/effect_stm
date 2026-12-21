//! Compare the same flag update with two u64 or two eight-field arguments.
//! Use bench/comparison_watermark.gdb on the release binary for stack usage.
#![forbid(unsafe_code)]

#[path = "../tests/support/backends.rs"]
mod backends;

use std::{hint::black_box, mem::size_of_val};
use stm::{
    Backend, Fault, Policy,
    containers::{Failure, Report},
};

stm::stm_module! {
    pub mod flags {
        pub struct Key { z:u64, y:u64, x:u64, w:u64, v:u64, u:u64, t:u64, a:u64 }
        pub shared { flag:bool }
        pub transaction scalar(left:u64,right:u64)->bool {
            let old=read(flag);
            write(flag,left < right);
            old
        }
        pub transaction record(left:Key,right:Key)->bool {
            let old=read(flag);
            write(flag,left < right);
            old
        }
    }
}

use flags::{Context, Key, Stm};

fn key(a: u64) -> Key {
    Key {
        z: 1,
        y: 2,
        x: 3,
        w: 4,
        v: 5,
        u: 6,
        t: 7,
        a,
    }
}

#[inline(never)]
fn warm() {
    black_box(&mut [0u8; 1024 * 1024]);
}

#[inline(never)]
fn marker() {
    black_box(());
}

#[inline(never)]
fn init<B: Backend>() -> (Stm<B>, Context<B>) {
    let initial = black_box(flags::Initial { flag: false });
    (Stm::with_initial(initial).unwrap(), Context::new())
}

macro_rules! fixture {
    ($tx:ident,$ty:ident,$low:expr,$high:expr) => {
        mod $tx {
            use super::*;
            use flags::$tx::{K, READ_BOUND, TEMP_WORDS, WRITE_BOUND, bind};

            #[inline(never)]
            fn update<B: Backend>(
                db: &Stm<B>,
                cx: &mut Context<B>,
                left: &$ty,
                right: &$ty,
                budget: u32,
            ) -> Report<bool> {
                let p = Policy::max_attempts(1)
                    .unwrap()
                    .with_instruction_budget(budget);
                bind(db, *black_box(left), *black_box(right))
                    .unwrap()
                    .run(cx, black_box(p))
            }

            #[inline(never)]
            pub fn probe<B: Backend>() {
                let (low, high) = black_box(($low, $high));
                marker();
                let (db, mut cx) = init::<B>();
                marker();
                let ok = black_box(update(&db, &mut cx, &low, &high, K));
                marker();
                // The final return runs out of budget after the pending write.
                let fail = black_box(update(&db, &mut cx, &high, &low, K - 1));
                marker();
                let recovery = black_box(update(&db, &mut cx, &high, &low, K));
                marker();
                // Returning the old flag distinguishes rollback from publication.
                assert_eq!(
                    [ok, fail, recovery].map(|r| {
                        assert_eq!((r.attempts, r.conflicts), (1, 0));
                        r.result
                    }),
                    [Ok(false), Err(Failure::Stm(Fault::Budget)), Ok(true)]
                );
                let call = bind(&db, low, high).unwrap();
                let exact = call.run_metered(
                    &mut cx,
                    Policy::max_attempts(1).unwrap().with_instruction_budget(K),
                );
                assert_eq!(
                    (exact.result, exact.attempts, exact.conflicts),
                    (Ok(false), 1, 0)
                );
                println!(
                    "{},{},{},{},{},{},{},{},{},{},{},{}",
                    B::ID,
                    stringify!($ty),
                    size_of_val(&low),
                    flags::FIXED_CELLS,
                    size_of_val(&db),
                    size_of_val(&cx),
                    size_of_val(&call),
                    size_of_val(&exact),
                    K,
                    READ_BOUND,
                    WRITE_BOUND,
                    TEMP_WORDS
                );
                assert!(db.into_values().flag);
            }
        }
    };
}

fixture!(scalar, u64, 8u64, 9u64);
fixture!(record, Key, key(8), key(9));

fn main() {
    warm();
    println!(
        "backend,type,argument_bytes,cells,store_bytes,context_bytes,call_bytes,report_bytes,k,reads,writes,temp_words"
    );
    backends::for_backends!(B => {
        scalar::probe::<B>();
        record::probe::<B>();
    });
}
