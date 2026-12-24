//! Layout and stack probes for the two SS-STM policies and version widths.
//! Run bench/ss-stm/watermark.gdb on this executable for the stack samples.
#![forbid(unsafe_code)]

use std::hint::black_box;
use stm::{
    Backend, Policy,
    dispatch::{BoundCall, Prepared, SharedError, Store},
};
use stm_backends::{SsStm, SsStmBase};
use stm_delegation::{Runtime, RuntimeWorker};

const N: usize = 1024;

stm::stm_module! {
    pub mod small {
        pub shared { values: [u32; 1024] }
        pub transaction increment(i: u32) -> u32 {
            let next = read(values[i]) + 1;
            write(values[i], next);
            next
        }
    }
}

stm::stm_module! {
    pub mod mixed {
        pub shared { values: [u32; 1024] }
        pub transaction increment(i: u32) -> u32 {
            let next = read(values[i]) + 1;
            write(values[i], next);
            next
        }
        pub transaction large(a: FixedStr<124>, b: FixedStr<124>,
                              c: FixedStr<124>, d: FixedStr<124>) -> FixedStr<124> {
            check(a < b);
            check(c < d);
            d
        }
    }
}

// Map the stack region before GDB writes the watermark below the first marker.
#[inline(never)]
fn warm() {
    black_box(&mut [0u8; 1024 * 1024]);
}

#[inline(never)]
fn marker() {
    black_box(());
}

// Keep initialization and execution in separate frames below the markers.
// Storage for the returned worker belongs to the caller.
#[inline(never)]
fn register<S: Store>(runtime: &Runtime<S>) -> RuntimeWorker<'_, S> {
    black_box(runtime).worker().unwrap()
}

#[inline(never)]
fn issue<S, C>(worker: &mut RuntimeWorker<'_, S>, call: C) -> u32
where
    S: Store<Failure = SharedError>,
    C: BoundCall<S, Output = u32>,
{
    black_box(worker).run(black_box(call)).unwrap()
}

#[inline(never)]
fn direct(run: impl FnOnce() -> u32) -> u32 {
    black_box(run)()
}

#[inline(never)]
fn probe<'a, B: Backend, T, C>(module: &str, db: &'a T, call: C, run: impl FnOnce() -> u32)
where
    &'a T: Store<Backend = B, Failure = SharedError>,
    C: BoundCall<&'a T, Output = u32>,
{
    let runtime = Runtime::builder(db)
        .max_attempts(16)
        .yield_hook(std::thread::yield_now)
        .build()
        .unwrap();
    let initial = runtime.allocated_bytes();

    marker();
    let mut worker = register(&runtime);
    marker();
    let first = black_box(issue(&mut worker, call));
    marker();
    let second = black_box(direct(run));
    marker();

    assert_eq!((first, second), (1, 2));
    assert_eq!(worker.id(), Some(0));
    println!(
        "{},{module},{N},{},{},{},{},{},{},{},{},{},{},{initial},{}",
        B::ID,
        size_of::<B::Store<N>>(),
        size_of::<B::Scratch<16, 16>>(),
        size_of::<B::Tx<'_, N, 16, 16>>(),
        size_of::<T>(),
        size_of::<<&T as Store>::Context>(),
        size_of::<<&T as Store>::Request>(),
        size_of::<Prepared<<&T as Store>::Request>>(),
        size_of::<<&T as Store>::Reply>(),
        size_of_val(&runtime),
        runtime.worker_bytes(),
        runtime.allocated_bytes(),
    );
}

fn measure<B: Backend>() {
    macro_rules! module {
        ($name:ident) => {{
            use $name::*;
            let db = Stm::<B>::with_initial(Initial { values: [0; N] }).unwrap();
            let i = black_box(17);
            let call = increment::bind(&db, i).unwrap();
            let plain = increment::bind(&db, i).unwrap();
            let mut cx = Context::<B>::new();
            let policy = Policy::max_attempts(16).unwrap();
            probe(stringify!($name), &db, call, || {
                plain.run(&mut cx, black_box(policy)).result.unwrap()
            });
            assert_eq!(db.into_values().values[i as usize], 2);
        }};
    }
    module!(small);
    module!(mixed);
}

fn main() {
    warm();
    println!(
        "backend,module,cells,backend_store_bytes,scratch_16_16_bytes,tx_16_16_bytes,\
         store_bytes,context_bytes,request_bytes,prepared_bytes,reply_bytes,runtime_bytes,\
         worker_bytes,initial_heap_bytes,registered_heap_bytes"
    );
    measure::<SsStm>();
    measure::<SsStmBase>();
    #[cfg(feature = "version32")]
    {
        measure::<stm_backends::v32::SsStm>();
        measure::<stm_backends::v32::SsStmBase>();
    }
}
