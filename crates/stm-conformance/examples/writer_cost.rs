//! Measure setup and the two begin paths independently of request latency.
#![forbid(unsafe_code)]

use std::{hint::black_box, time::Instant};
use stm_backends::model::{Dcotl, Dctl, Observer, Step};
use stm_spi::{Attempt, Backend};

struct Deferred;
impl Observer for Deferred {
    fn defer_writer_id() -> bool {
        true
    }
    fn step(_: Step) {}
}

fn measure<B: Backend, D: Backend>(bits: u32) {
    const N: usize = 1001;
    let store = D::init([0]);
    let mut samples = [[0; N]; 3];
    for i in 0..N + 100 {
        let start = Instant::now();
        let _ = black_box(B::scratch::<16, 8>());
        let setup = start.elapsed();
        let mut scratch = D::scratch::<16, 8>();
        let mut begin = || {
            let start = Instant::now();
            let tx = black_box(D::begin(&store, &mut scratch)).unwrap();
            let elapsed = start.elapsed();
            tx.abort();
            elapsed
        };
        for (row, time) in samples.iter_mut().zip([setup, begin(), begin()]) {
            if i >= 100 {
                row[i - 100] = time.as_nanos();
            }
        }
    }
    for (phase, mut times) in ["scratch", "deferred_begin", "reused_begin"]
        .into_iter()
        .zip(samples)
    {
        times.sort_unstable();
        println!(
            "{},{bits},{phase},{},{}",
            B::ID,
            times[N / 2],
            times[(N * 95).div_ceil(100) - 1]
        );
    }
}

fn main() {
    println!("backend,writer_id_bits,phase,p50_ns,p95_ns");
    measure::<stm_backends::Dctl, Dctl<Deferred>>(stm_backends::Dctl::WRITER_ID_BITS);
    measure::<stm_backends::Dcotl, Dcotl<Deferred>>(stm_backends::Dcotl::WRITER_ID_BITS);
    #[cfg(feature = "version32")]
    {
        measure::<stm_backends::v32::Dctl, stm_backends::v32::model::Dctl<Deferred>>(
            stm_backends::v32::Dctl::WRITER_ID_BITS,
        );
        measure::<stm_backends::v32::Dcotl, stm_backends::v32::model::Dcotl<Deferred>>(
            stm_backends::v32::Dcotl::WRITER_ID_BITS,
        );
    }
}
