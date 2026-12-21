//! Host-only maintenance timing, separate from stm-bench and its request stream.
#![forbid(unsafe_code)]

use std::{
    hint::black_box,
    sync::mpsc::{Sender, channel},
    thread,
    time::Instant,
};

use stm::{Attempt, Backend, ConflictReason, Fault, Policy, PoolOwner, Rebase, RebaseError};
use stm_backends::{Dcotl, Dctl, Multiverse, Norec, Tl2, TwoPlsf};
use stm_host::PoolStore;
use stm_spi::{SegmentedRebase, SegmentedStore};
use stm_workloads::bank;

stm::stm_module! {
    pub mod nodes {
        pub transaction insert(p: SegmentedPool<64,16,1>, value: u32) -> u32 {
            let q = alloc(p);
            write(p[q].value, value);
            write(p.root, q);
            read(p[q].value)
        }
        pub transaction lookup(p: SegmentedPool<64,16,1>) -> u32 {
            let q = read(p.root);
            read(p[q].value)
        }
    }
}

const SAMPLES: usize = 31;
const WARMUP: usize = 3;
const VALUE: u32 = 42;

// Each worker has one accepted, bound request. Closing its input drains
// that request and ends the worker. Channel closure also unblocks peers
// if a worker fails to start or bind.
struct Ready {
    worker: usize,
    inputs: Sender<Sender<()>>,
}

fn wait_for_close(ready: Option<Ready>) {
    if let Some(ready) = ready {
        let (input, requests) = channel();
        ready.inputs.send(input).unwrap();
        drop(ready);
        assert!(requests.recv().is_err());
    }
}

fn cycle<S: Sync, C: Send>(
    db: &mut S,
    contexts: &mut [C],
    read: impl Fn(&S, &mut C, Option<Ready>) -> Instant + Sync,
    rebase: fn(&mut S) -> Result<(), RebaseError>,
    resume: fn(&mut S),
) -> [u128; 3] {
    let workers = contexts.len();
    let close = thread::scope(|scope| {
        let (ready, inputs) = channel();
        let shared = &*db;
        let read = &read;
        let mut threads = Vec::with_capacity(workers);
        for (worker, cx) in contexts.iter_mut().enumerate() {
            let signal = Ready {
                worker,
                inputs: ready.clone(),
            };
            threads.push(scope.spawn(move || read(shared, cx, Some(signal))));
        }
        drop(ready);
        let inputs: Vec<_> = inputs.into_iter().collect();
        assert_eq!(inputs.len(), workers);
        let close = Instant::now();
        drop(inputs);
        for worker in threads {
            assert!(worker.join().unwrap() >= close);
        }
        close
    });
    let joined = Instant::now();
    rebase(black_box(&mut *db)).unwrap();
    black_box(&*db);
    let maintained = Instant::now();
    resume(db);
    let first = thread::scope(|scope| {
        let shared = &*db;
        let read = &read;
        let threads: Vec<_> = contexts
            .iter_mut()
            .map(|cx| scope.spawn(move || read(shared, cx, None)))
            .collect();
        threads
            .into_iter()
            .map(|w| w.join().unwrap())
            .min()
            .unwrap()
    });
    [
        joined.checked_duration_since(close).unwrap().as_nanos(),
        maintained
            .checked_duration_since(joined)
            .unwrap()
            .as_nanos(),
        first.checked_duration_since(maintained).unwrap().as_nanos(),
    ]
}

fn delayed_clock<B: Backend>() -> bool {
    matches!(
        B::ID.strip_suffix("-64").unwrap_or(B::ID),
        Dctl::ID | Dcotl::ID
    )
}

fn fixed<B: Rebase, const N: usize>(workers: usize) -> [u128; 3] {
    let mut initial = std::array::from_fn(|i| i as u32);
    initial[0] = VALUE - 1;
    let mut db = bank::Stm::<B, N>::new(initial);
    let mut contexts: Vec<_> = (0..workers)
        .map(|_| bank::Context::<B, 1, 1>::new())
        .collect();
    let policy = Policy::max_attempts(3).unwrap();
    let update = bank::increment::bind(&db, db.tvar(0).unwrap())
        .unwrap()
        .run(&mut contexts[0], policy);
    assert_eq!(
        (update.result, update.attempts, update.conflicts),
        (Ok(VALUE), 1, 0)
    );
    let sample = cycle(
        &mut db,
        &mut contexts,
        |db, cx, ready| {
            let call = bank::read_one::bind(db, db.tvar(0).unwrap()).unwrap();
            // Only the other DCTL/DCOTL reader needs to advance the clock.
            let conflicts =
                u32::from(delayed_clock::<B>() && ready.as_ref().is_some_and(|r| r.worker != 0));
            wait_for_close(ready);
            let r = call.run(cx, policy);
            let done = Instant::now();
            assert_eq!(
                (r.result, r.attempts, r.conflicts),
                (Ok(VALUE), 1 + conflicts, conflicts)
            );
            done
        },
        bank::Stm::rebase,
        |_| {},
    );
    initial[0] = VALUE;
    assert_eq!(db.into_values(), initial);
    sample
}

type Pool<B> = PoolStore<B, 14, 64, 16, 1>;

fn snapshot<B: SegmentedRebase>(db: &Pool<B>, cells: usize, after_insert: bool) -> Vec<u32> {
    let mut scratch = B::scratch::<2, 0>();
    // The fresh reader must advance a DCTL/DCOTL clock once when it
    // encounters the inserted data. This check is outside the timing.
    let mut advance = after_insert && delayed_clock::<B>();
    let values = (0..cells)
        .map(|i| {
            loop {
                let mut tx = db.begin(&mut scratch).unwrap();
                match tx.read(i) {
                    Err(Fault::Conflict(ConflictReason::Read)) if advance => {
                        advance = false;
                        tx.abort();
                    }
                    result => {
                        let value = result.unwrap();
                        tx.commit().unwrap();
                        break value;
                    }
                }
            }
        })
        .collect();
    assert!(!advance);
    values
}

fn segmented<B: SegmentedRebase>(workers: usize, segments: usize) -> [u128; 3] {
    let mut db = Pool::<B>::try_new([0; 14], segments, u64::MAX).unwrap();
    let mut contexts: Vec<_> = (0..workers)
        .map(|_| nodes::Context::<B, 16, 16>::new())
        .collect();
    let policy = Policy::max_attempts(3).unwrap();
    let update = nodes::insert::bind(&db, db.pool(), VALUE)
        .unwrap()
        .run(&mut contexts[0], policy);
    assert_eq!(
        (update.result, update.attempts, update.conflicts),
        (Ok(VALUE), 1, 0)
    );
    let cells = 14 + segments * 16 * 3;
    let before = snapshot(&db, cells, true);
    let sample = cycle(
        &mut db,
        &mut contexts,
        |db, cx, ready| {
            let call = nodes::lookup::bind(db, db.pool()).unwrap();
            wait_for_close(ready);
            let r = call.run(cx, policy);
            let done = Instant::now();
            // Concurrent readers can race to register their snapshots.
            let limit = if workers == 1 { 1 } else { 3 };
            assert_eq!(r.result, Ok(VALUE));
            assert!((1..=limit).contains(&r.attempts));
            assert_eq!(r.conflicts, r.attempts - 1);
            done
        },
        Pool::rebase,
        |db| assert!(db.resume_growth().unwrap().is_none()),
    );
    assert_eq!(snapshot(&db, cells, false), before);
    sample
}

fn percentiles(mut values: [u128; SAMPLES]) -> [u128; 2] {
    values.sort_unstable();
    [50, 95].map(|p| values[(p * SAMPLES).div_ceil(100) - 1])
}

fn measure<B: Rebase>(workers: usize, fixed: usize, segments: usize, run: impl Fn() -> [u128; 3]) {
    for _ in 0..WARMUP {
        run();
    }
    let rows: [_; SAMPLES] = std::array::from_fn(|_| run());
    let key = format!("{},{fixed},{segments},{workers}", B::ID);
    for (i, [stop, body, restart]) in rows.iter().enumerate() {
        println!("{key},{i},{stop},{body},{restart}");
    }
    eprint!("{key},{SAMPLES}");
    for column in 0..3 {
        let [p50, p95] = percentiles(rows.map(|r| r[column]));
        eprint!(",{p50},{p95}");
    }
    eprintln!();
}

fn sizes<B: SegmentedRebase>(workers: usize) {
    measure::<B>(workers, 64, 0, || fixed::<B, 64>(workers));
    measure::<B>(workers, 4096, 0, || fixed::<B, 4096>(workers));
    for k in [2, 64] {
        measure::<B>(workers, 14, k, || segmented::<B>(workers, k));
    }
}

fn main() {
    assert_eq!(std::env::args_os().len(), 1, "expected no arguments");
    println!("backend,fixed,segments,workers,sample,stop_ns,rebase_ns,restart_ns");
    eprintln!(
        "backend,fixed,segments,workers,n,stop_p50_ns,stop_p95_ns,rebase_p50_ns,rebase_p95_ns,restart_p50_ns,restart_p95_ns"
    );
    for workers in [1, 2] {
        sizes::<Tl2>(workers);
        sizes::<Norec>(workers);
        sizes::<Multiverse>(workers);
        sizes::<TwoPlsf>(workers);
        sizes::<Dctl>(workers);
        sizes::<Dcotl>(workers);
        #[cfg(feature = "version64")]
        {
            use stm_backends::{
                DcotlWide, DctlWide, MultiverseWide, NorecWide, Tl2Wide, TwoPlsfWide,
            };
            sizes::<Tl2Wide>(workers);
            sizes::<NorecWide>(workers);
            sizes::<MultiverseWide>(workers);
            sizes::<TwoPlsfWide>(workers);
            sizes::<DctlWide>(workers);
            sizes::<DcotlWide>(workers);
        }
    }
}

#[test]
fn nearest_rank_on_unsorted_and_tied_samples() {
    assert_eq!(
        percentiles(std::array::from_fn(|i| (31 - i) as u128)),
        [16, 30]
    );
    assert_eq!(percentiles([17; SAMPLES]), [17, 17]);
}
