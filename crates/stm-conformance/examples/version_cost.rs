//! Host-only layout measurements and a separate single-writer lock probe.
//! Do not link the instrumented observer into the AOT benchmark.
#![forbid(unsafe_code)]

use std::{cell::Cell, hint::black_box, time::Instant};
use stm_backends::{
    Dcotl, Dctl, Multiverse, Norec, Tl2, TwoPlsf,
    model::{FixedFixture, Observer, Step},
};
use stm_spi::{Attempt, Backend, SegmentedBackend};

#[derive(Default, Clone, Copy)]
struct Window {
    acquired: Option<Instant>,
    released: Option<Instant>,
    stores: usize,
}

thread_local! {
    static CLOCK: Cell<Window> = Cell::default();
}

struct Probe<const STORES: usize>;
impl<const STORES: usize> Observer for Probe<STORES> {
    fn step(step: Step) {
        // Reset after begin, so neither worker ID allocation nor admission
        // can masquerade as acquisition. One blind write has no read locks.
        let mut window = CLOCK.get();
        match step {
            Step::Cas(Ok(_)) if window.acquired.is_none() => window.acquired = Some(Instant::now()),
            #[cfg(feature = "version64")]
            Step::Cas64(Ok(_)) if window.acquired.is_none() => {
                window.acquired = Some(Instant::now())
            }
            Step::Store(_) => {
                window.stores += 1;
                if window.stores == STORES {
                    window.released = Some(Instant::now());
                }
            }
            #[cfg(feature = "version64")]
            Step::Store64(_) => {
                window.stores += 1;
                if window.stores == STORES {
                    window.released = Some(Instant::now());
                }
            }
            _ => return,
        }
        CLOCK.set(window);
    }
}

fn windows<B: Backend>(stores: usize) -> [u128; 3] {
    const SAMPLES: usize = 1001;
    let db = B::init([0; 1024]);
    let mut cx = B::scratch::<16, 8>();
    let mut samples = [0; SAMPLES];
    for i in 0..SAMPLES + 100 {
        let mut tx = B::begin(&db, &mut cx).unwrap();
        tx.write(black_box(0), black_box(i as u32)).unwrap();
        CLOCK.set(Window::default());
        tx.commit().unwrap();
        let sample = CLOCK.take();
        assert_eq!(sample.stores, stores, "{}", B::ID);
        let ns = sample
            .released
            .unwrap()
            .checked_duration_since(sample.acquired.unwrap())
            .unwrap()
            .as_nanos();
        if i >= 100 {
            samples[i - 100] = ns;
        }
    }
    assert_eq!(B::into_values(db)[0], (SAMPLES + 99) as u32);
    samples.sort_unstable();
    [50, 95, 100].map(|p| samples[(p * SAMPLES).div_ceil(100) - 1])
}

fn measure<B: FixedFixture + SegmentedBackend, const STORES: usize>(bits: Option<u32>) {
    let [median, p95, max] = windows::<B::Instrumented<Probe<STORES>>>(STORES);
    println!(
        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{median},{p95},{max}",
        B::ID,
        bits.map_or_else(String::new, |b| b.to_string()),
        size_of::<B::Store<64>>(),
        size_of::<B::Store<256>>(),
        size_of::<B::Store<1024>>(),
        align_of::<B::Store<1024>>(),
        size_of::<B::Cell>(),
        align_of::<B::Cell>(),
        size_of::<B::Scratch<8, 4>>(),
        size_of::<B::Scratch<16, 8>>(),
        size_of::<B::Scratch<17, 8>>(),
        align_of::<B::Scratch<16, 8>>(),
        size_of::<B::Tx<'static, 1024, 16, 8>>(),
        align_of::<B::Tx<'static, 1024, 16, 8>>(),
        STORES
    );
}

fn main() {
    println!(
        "backend,writer_id_bits,store64,store256,store1024,store_align,cell,cell_align,scratch8_4,scratch16_8,scratch17_8,scratch_align,tx,tx_align,stores,hold_p50_ns,hold_p95_ns,hold_max_ns"
    );
    // One value and one unlock. Deferred clocks and Multiverse also
    // write the version of the cell. Multiverse has no registered reader.
    measure::<Tl2, 2>(None);
    measure::<Norec, 2>(None);
    measure::<Dctl, 3>(Some(Dctl::WRITER_ID_BITS));
    measure::<Dcotl, 3>(Some(Dcotl::WRITER_ID_BITS));
    measure::<TwoPlsf, 2>(None);
    measure::<Multiverse, 3>(None);
    #[cfg(feature = "version64")]
    {
        use stm_backends::{DcotlWide, DctlWide, MultiverseWide, NorecWide, Tl2Wide, TwoPlsfWide};
        measure::<Tl2Wide, 2>(None);
        measure::<NorecWide, 2>(None);
        measure::<DctlWide, 3>(Some(DctlWide::WRITER_ID_BITS));
        measure::<DcotlWide, 3>(Some(DcotlWide::WRITER_ID_BITS));
        measure::<TwoPlsfWide, 2>(None);
        measure::<MultiverseWide, 3>(None);
    }
}

#[test]
fn one_write_observes_an_acquisition_and_the_expected_stores() {
    main();
}
