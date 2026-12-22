//! Untimed host-only resource probe. One implementation per executable.
#![forbid(unsafe_code)]

#[cfg(workload = "batch")]
mod batch;
#[cfg(not(workload = "batch"))]
mod fixed;

#[cfg(workload = "batch")]
use batch as case;
#[cfg(not(workload = "batch"))]
use fixed as case;

#[cfg(rq1)]
mod bodies {
    include!(env!("RQ1_SOURCE"));
}

include!(env!("SELECTION"));

#[cfg(watermark)]
#[inline(never)]
fn warm_stack() {
    std::hint::black_box(&mut [0_u8; 1024 * 1024]);
}

#[cfg(watermark)]
#[inline(never)]
fn marker() {
    std::hint::black_box(());
}

#[cfg(not(watermark))]
#[inline(always)]
fn marker() {}

// Keep the concrete selection visible in both the link map and nm.
#[inline(never)]
fn selected<T, const WORKLOAD: usize, const BODY: usize>() {
    case::probe();
    std::hint::black_box(());
}

fn main() {
    #[cfg(watermark)]
    {
        warm_stack();
        let (inputs, results) = case::buffers();
        println!("{ID},{inputs},{results}");
    }
    selected::<B, WORKLOAD, BODY>();
}
