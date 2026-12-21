//! Compare identical two-cell transactions. Run bench/value_watermark.gdb
//! for stack usage and run this example separately with --timing for latency.
#![forbid(unsafe_code)]

#[path = "../tests/support/backends.rs"]
mod backends;

use std::{cell::Cell, hint::black_box, mem::size_of_val, time::Instant};
use stm::{Backend, Fault, Policy, containers::Failure};
use stm_backends::model::{Global, Observer, Step};

#[inline(never)]
fn warm() {
    black_box(&mut [0u8; 1024 * 1024]);
}

#[inline(never)]
fn marker() {
    black_box(());
}

fn policy() -> Policy {
    Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

// Global emits the acquisition CAS, two publications and a final unlock.
// Time only acquisition and unlock, including observer and clock overhead.
// Validate the trace outside the critical section.
struct Clock;
thread_local! {
    static BEGIN: Cell<Option<Instant>> = const { Cell::new(None) };
    static STORES: Cell<usize> = const { Cell::new(0) };
    static END: Cell<Option<(Instant, u32)>> = const { Cell::new(None) };
}

impl Observer for Clock {
    fn step(step: Step) {
        match step {
            Step::Cas(Ok(_)) => BEGIN.set(Some(Instant::now())),
            Step::Store(value) => {
                let count = STORES.get().saturating_add(1);
                STORES.set(count);
                if count == 3 {
                    END.set(Some((Instant::now(), value)));
                }
            }
            _ => {}
        }
    }
}

fn time(name: &str, mut run: impl FnMut(bool)) {
    let mut samples = Vec::with_capacity(10_000);
    for i in 0..11_000 {
        run(i % 2 == 0);
        assert_eq!(STORES.take(), 3);
        let (end, unlock) = END.take().unwrap();
        assert_eq!(unlock, 0);
        let duration = end.duration_since(BEGIN.take().unwrap());
        if i >= 1_000 {
            samples.push(duration.as_nanos());
        }
    }
    samples.sort_unstable();
    println!(
        "{name},{},{},{}",
        samples.len(),
        samples[4999],
        samples[9899]
    );
}

macro_rules! fixture {
    ($name:ident, $ty:ident) => {
        mod $name {
            use super::*;

            stm::stm_module! {
                pub mod pair {
                    pub shared { x: $ty, y: $ty }
                    pub transaction add(delta: $ty) -> $ty {
                        write(x, read(x) + delta);
                        let next = read(y) + delta;
                        write(y, next);
                        next
                    }
                }
            }

            #[inline(never)]
            fn init<B: Backend>() -> (pair::Stm<B>, pair::Context<B>) {
                let initial = black_box(pair::Initial { x: 3, y: 4 });
                (
                    pair::Stm::with_initial(initial).unwrap(),
                    pair::Context::new(),
                )
            }

            #[inline(never)]
            fn add<B: Backend>(
                db: &pair::Stm<B>,
                cx: &mut pair::Context<B>,
                delta: $ty,
            ) -> stm::containers::Report<$ty> {
                pair::add::bind(db, black_box(delta))
                    .unwrap()
                    .run(cx, black_box(policy()))
            }

            #[inline(never)]
            pub fn probe<B: Backend>() {
                marker();
                let (db, mut cx) = init::<B>();
                marker();
                let ok = black_box(add(&db, &mut cx, 1));
                marker();
                // x reaches MAX, then y overflows after the tentative write.
                let fail = black_box(add(&db, &mut cx, <$ty>::MAX - 4));
                marker();
                let recovery = black_box(add(&db, &mut cx, -1));
                marker();
                let call = pair::add::bind(&db, 1).unwrap();
                println!(
                    "{},{},{},{},{},{},{},{},{},{},{}",
                    B::ID,
                    stringify!($ty),
                    pair::FIXED_CELLS,
                    size_of_val(&db),
                    size_of_val(&cx),
                    size_of_val(&call),
                    size_of_val(&ok),
                    pair::add::K,
                    pair::add::READ_BOUND,
                    pair::add::WRITE_BOUND,
                    pair::add::TEMP_WORDS
                );
                assert_eq!(
                    [ok, fail, recovery].map(|r| {
                        assert_eq!((r.attempts, r.conflicts), (1, 0));
                        r.result
                    }),
                    [Ok(5), Err(Failure::Stm(Fault::Arithmetic)), Ok(4)]
                );
                let values = db.into_values();
                assert_eq!((values.x, values.y), (3, 4));
            }

            pub fn timing() {
                let (db, mut cx) = init::<Global<Clock>>();
                time(stringify!($ty), |up| {
                    let r = add(&db, &mut cx, if up { 1 } else { -1 });
                    assert_eq!(r.result, Ok(if up { 5 } else { 4 }));
                });
            }
        }
    };
}

fixture!(small, i16);
fixture!(control, i32);

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--timing") {
        println!("type,samples,p50_ns,p99_ns");
        small::timing();
        control::timing();
        return;
    }
    warm();
    println!(
        "backend,type,cells,store_bytes,context_bytes,call_bytes,report_bytes,k,reads,writes,temp_words"
    );
    backends::for_backends!(B => {
        small::probe::<B>();
        control::probe::<B>();
    });
}
