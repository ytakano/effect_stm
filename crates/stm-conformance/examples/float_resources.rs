//! Host-only probe for calibration::correct, using one worker on a fixed store.
//! Measure lock windows with the test observer. Read counters in a separate run.
#![forbid(unsafe_code)]

use std::{cell::Cell, hint::black_box, time::Instant};
use stm::{Backend, Policy};
use stm_backends::{
    DcotlWithCounters, DctlWithCounters, MultiverseWithCounters, NorecWithCounters,
    Tl2WithCounters, TwoPlsfWithCounters,
    model::{Dcotl, Dctl, Global, Multiverse, Norec, Observer, Step, Tl2, TwoPlsf},
};
use stm_workloads::calibration::{Context, Initial, Reading, Stm, Values, correct};

#[derive(Clone, Copy, Default)]
struct Window {
    first: Option<Instant>,
    last: Option<Instant>,
    cas: usize,
    stores: usize,
    readers: usize,
    releases: usize,
}

thread_local! { static WINDOW: Cell<Window> = Cell::default(); }

// Uncontended writers acquire the first lock with a CAS. For 2PLSF, count
// from the first reader bit through the final reader release. The following
// participant release is outside this window.
struct Probe<const STORES: usize, const READ_LOCKS: bool = false>;
impl<const STORES: usize, const READ_LOCKS: bool> Observer for Probe<STORES, READ_LOCKS> {
    fn step(step: Step) {
        let mut w = WINDOW.get();
        match step {
            Step::Cas(Ok(_)) | Step::Cas64(Ok(_)) => {
                w.cas += 1;
                if !READ_LOCKS && w.cas == 1 {
                    w.first = Some(Instant::now());
                }
            }
            Step::Store(_) | Step::Store64(_) => {
                w.stores += 1;
                if !READ_LOCKS && w.stores == STORES {
                    w.last = Some(Instant::now());
                }
            }
            Step::FetchOr(_) if READ_LOCKS => {
                w.readers += 1;
                if w.readers == 1 {
                    w.first = Some(Instant::now());
                }
            }
            Step::FetchAnd(_) if READ_LOCKS => {
                w.releases += 1;
                if w.releases == 3 {
                    w.last = Some(Instant::now());
                }
            }
            _ => return,
        }
        WINDOW.set(w);
    }
}

fn update<B: Backend>(db: &Stm<B>, cx: &mut Context<B>, odd: bool) {
    let offset = if odd { -0.5 } else { 0.5 };
    let call = correct::bind(db, black_box(1), black_box(-1.0), black_box(offset)).unwrap();
    let report = call.run(
        cx,
        Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(correct::K),
    );
    let r = report.result.unwrap();
    assert_eq!((report.attempts, report.conflicts), (1, 0));
    assert_eq!(
        (r.signal, r.total),
        if odd { (1.0, 0.5) } else { (-1.0, 1.0) }
    );
}

fn measure<B: Backend, D: Backend>(name: &str, cas: usize, stores: usize, readers: bool) {
    // Warm up once before counting. DCTL allocates a worker ID on first use.
    let db = Stm::<D>::new().unwrap();
    let mut cx = Context::<D>::new();
    update(&db, &mut cx, false);
    let _ = cx.take_counters();
    update(&db, &mut cx, true);
    let validations = if let Some(counts) = cx.take_counters() {
        assert_eq!(counts.cas_attempts, Some(cas as u64));
        counts
            .validations
            .map_or_else(|| "-".to_owned(), |n| n.to_string())
    } else {
        "-".to_owned()
    };
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    let mut samples = Vec::with_capacity(10_000);
    for n in 0..11_000 {
        WINDOW.set(Window::default());
        update(&db, &mut cx, n % 2 != 0);
        let w = WINDOW.take();
        if n >= 1_000 {
            assert_eq!((w.cas, w.stores), (cas, stores), "{name}");
            assert_eq!(
                (w.readers, w.releases),
                if readers { (3, 4) } else { (0, 0) }
            );
            samples.push(w.last.unwrap().duration_since(w.first.unwrap()).as_nanos());
        }
    }
    samples.sort_unstable();
    println!(
        "{name},{cas},{validations},{},{}",
        samples[4_999], samples[9_899]
    );
}

fn main() {
    eprintln!(
        "Reading {} bytes, Initial {} bytes, Values {} bytes",
        size_of::<Reading>(),
        size_of::<Initial>(),
        size_of::<Values>()
    );
    println!("backend,cas,validations,p50_ns,p99_ns");
    measure::<Global<Probe<4>>, stm_backends::GlobalLock>("GlobalLock", 1, 4, false);
    measure::<Tl2<Probe<6>>, Tl2WithCounters>("TL2", 4, 6, false);
    measure::<Dctl<Probe<9>>, DctlWithCounters>("DCTL", 3, 9, false);
    measure::<Dcotl<Probe<9>>, DcotlWithCounters>("DCOTL", 3, 9, false);
    measure::<TwoPlsf<Probe<6, true>>, TwoPlsfWithCounters>("2PLSF", 4, 6, true);
    measure::<Multiverse<Probe<7>>, MultiverseWithCounters>("Multiverse", 1, 7, false);
    measure::<Norec<Probe<4>>, NorecWithCounters>("NOrec", 1, 4, false);
}
