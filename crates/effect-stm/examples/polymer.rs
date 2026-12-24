//! Reversible bonds on an open line of monomers. Run with
//! cargo +stable run --locked --release -p effect-stm --example polymer --features tl2
//! Append `-- --scale` for 1 to 16 threads or `-- --replica SEED` for one SS-STM run
//! stopped after 375,000 changes instead of a fixed number of proposals.
#![forbid(unsafe_code)]

use effect_stm::prelude::*;
use std::sync::{Barrier, Mutex};
use std::time::{Duration, Instant};

type Graph = [u32; 257];
type Proposal = (u32, u32);

#[cfg(any(feature = "ss-stm", feature = "tl2"))]
stm_module! {
    pub mod line {
        pub shared { sites: [u32; 257] = [0; 257] }
        pub transaction rewrite(i: u32, bond: u32) -> u32 {
            let a = read(sites[i]);
            let b = read(sites[i + 1]);
            if (a >> 1) != (b & 1) { abort(1); }
            if (a >> 1) == bond { return 0; }
            write(sites[i], (a & 1) | (bond << 1));
            write(sites[i + 1], (b & 2) | bond);
            1
        }
    }
}

// SplitMix64 supplies both the uniformly chosen edge and its proposed state.
fn proposals(mut seed: u64, count: usize) -> Vec<Proposal> {
    (0..count)
        .map(|_| {
            seed = seed.wrapping_add(0x9e3779b97f4a7c15);
            let mut x = seed;
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
            x ^= x >> 31;
            ((x & 255) as u32, u32::from((x >> 8) & 3 != 0))
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Counts {
    requests: usize,
    formed: usize,
    broken: usize,
    limits: usize,
}

fn validate(graph: &Graph, counts: &Counts) -> usize {
    assert_eq!(graph[0] & 1, 0);
    assert_eq!(graph[256] >> 1, 0);
    let mut bonds = 0;
    for pair in graph.windows(2) {
        assert_eq!(pair[0] >> 1, pair[1] & 1);
        bonds += (pair[1] & 1) as usize;
    }
    assert_eq!(bonds + counts.broken, counts.formed);
    bonds
}

fn measure<const TARGET: usize, F: FnMut(u32, u32) -> Result<u32, Failure>>(
    input: &[Proposal],
    threads: usize,
    worker: impl Fn() -> F + Sync,
) -> (Counts, Duration) {
    assert!(input.len().is_multiple_of(threads) && !input.is_empty());
    assert!(TARGET == 0 || threads == 1);
    let ready = Barrier::new(threads);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in input.chunks(input.len() / threads) {
            let (worker, ready) = (&worker, &ready);
            handles.push(scope.spawn(move || {
                let mut apply = worker();
                let mut counts = Counts::default();
                ready.wait();
                let start = Instant::now();
                counts.requests = chunk.len();
                for (i, &(index, bond)) in chunk.iter().enumerate() {
                    match apply(index, bond) {
                        Ok(0) => (),
                        Ok(1) if bond == 1 => counts.formed += 1,
                        Ok(1) => counts.broken += 1,
                        Err(Failure::RetryLimit { .. }) => counts.limits += 1,
                        other => panic!("unexpected rewrite result: {other:?}"),
                    }
                    if TARGET != 0 && counts.formed + counts.broken == TARGET {
                        counts.requests = i + 1;
                        break;
                    }
                }
                (start, Instant::now(), counts)
            }));
        }
        let mut first = None::<Instant>;
        let mut last = None;
        let mut total = Counts::default();
        for handle in handles {
            let (start, end, counts) = handle.join().unwrap();
            first = Some(first.map_or(start, |t| t.min(start)));
            last = last.max(Some(end));
            total.requests += counts.requests;
            total.formed += counts.formed;
            total.broken += counts.broken;
            total.limits += counts.limits;
        }
        if TARGET != 0 {
            assert_eq!(
                total.formed + total.broken,
                TARGET,
                "proposal budget exhausted"
            );
        }
        (total, last.unwrap() - first.unwrap())
    })
}

type Run = (Graph, Counts, Duration);

fn locked(input: &[Proposal], threads: usize) -> Run {
    let graph = Mutex::new([0u32; 257]);
    let (counts, elapsed) = measure::<0, _>(input, threads, || {
        |index, bond| {
            let i = index as usize;
            let mut sites = graph.lock().unwrap();
            assert_eq!(sites[i] >> 1, sites[i + 1] & 1);
            if sites[i] >> 1 == bond {
                return Ok(0);
            }
            sites[i] ^= 2;
            sites[i + 1] ^= 1;
            Ok(1)
        }
    });
    (graph.into_inner().unwrap(), counts, elapsed)
}

#[cfg(any(feature = "ss-stm", feature = "tl2"))]
fn transactional<B: Backend, const TARGET: usize>(input: &[Proposal], threads: usize) -> Run {
    let db = line::Stm::<B>::new().unwrap();
    let (counts, elapsed) = measure::<TARGET, _>(input, threads, || {
        let mut worker = db.worker();
        move |i, bond| worker.rewrite(i, bond)
    });
    (db.into_values().sites, counts, elapsed)
}

type Method = (&'static str, fn(&[Proposal], usize) -> Run);
const METHODS: &[Method] = &[
    ("mutex", locked),
    #[cfg(feature = "ss-stm")]
    ("ss-stm", transactional::<SsStm, 0>),
    #[cfg(feature = "tl2")]
    ("tl2", transactional::<Tl2, 0>),
];

#[cfg(feature = "ss-stm")]
const REPLICA: &[Method] = &[("ss-stm", transactional::<SsStm, 375_000>)];

fn main() -> Result<(), &'static str> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (seeds, workers, methods, budget): (_, &[usize], &[Method], _) = match args.as_slice() {
        [] => (1..=5, &[1, 4], METHODS, 1_000_000),
        [flag] if flag == "--scale" => (1..=5, &[1, 2, 4, 8, 16], METHODS, 1_000_000),
        #[cfg(feature = "ss-stm")]
        [flag, value] if flag == "--replica" => {
            let seed = value.parse::<u64>().map_err(|_| "expected a u64 seed")?;
            (seed..=seed, &[1], REPLICA, 1_100_000)
        }
        #[cfg(not(feature = "ss-stm"))]
        [flag, _] if flag == "--replica" => return Err("enable ss-stm"),
        _ => return Err("usage: polymer [--scale | --replica SEED]"),
    };
    println!("backend,threads,seed,requests,formed,broken,limits,bonds,elapsed_ns");
    for seed in seeds {
        let input = proposals(seed, budget);
        for &threads in workers {
            let mut reference = None;
            for offset in 0..methods.len() {
                let (name, run) = methods[(seed as usize + offset) % methods.len()];
                let (graph, counts, elapsed) = run(&input, threads);
                let bonds = validate(&graph, &counts);
                let Counts {
                    requests,
                    formed,
                    broken,
                    limits,
                } = counts;
                if threads == 1 {
                    assert_eq!(limits, 0);
                    let actual = (graph, counts);
                    assert_eq!(&actual, reference.get_or_insert(actual));
                }
                println!(
                    "{name},{threads},{seed},{requests},{formed},{broken},{limits},{bonds},{}",
                    elapsed.as_nanos()
                );
            }
        }
    }
    Ok(())
}

#[test]
fn adjacent_edges_and_endpoints() {
    let input = [(0, 1), (1, 1), (0, 1), (255, 1), (0, 0), (0, 0)];
    for &(_, run) in METHODS {
        let (graph, counts, _) = run(&input, 1);
        assert_eq!(validate(&graph, &counts), 2);
        assert_eq!(&graph[..3], &[0, 2, 1]);
        assert_eq!(&graph[255..], &[2, 1]);
        assert_eq!(
            counts,
            Counts {
                requests: input.len(),
                formed: 3,
                broken: 1,
                limits: 0
            }
        );
    }
}

#[test]
fn parallel_conservation() {
    let input = proposals(17, 4096);
    for &(_, run) in METHODS {
        let (graph, counts, _) = run(&input, 4);
        validate(&graph, &counts);
        assert!(counts.formed > 0);
    }
}

#[cfg(any(feature = "ss-stm", feature = "tl2"))]
#[test]
fn invalid_edge_leaves_worker_reusable() {
    fn check<B: Backend>() {
        let db = line::Stm::<B>::new().unwrap();
        let mut worker = db.worker();
        assert_eq!(
            worker.rewrite(256, 1),
            Err(Failure::Stm(Fault::OutOfBounds))
        );
        assert_eq!(worker.rewrite(255, 1), Ok(1));
        let mut expected = [0; 257];
        expected[255] = 2;
        expected[256] = 1;
        assert_eq!(db.into_values().sites, expected);
    }
    #[cfg(feature = "ss-stm")]
    check::<SsStm>();
    #[cfg(feature = "tl2")]
    check::<Tl2>();
}

#[cfg(feature = "ss-stm")]
#[test]
fn replica_counts_changes_and_stops_at_target() {
    let input = [(0, 0), (0, 1), (0, 1), (0, 0), (0, 1)];
    let (graph, counts, _) = transactional::<SsStm, 2>(&input, 1);
    assert_eq!(counts.requests, 4);
    assert_eq!((counts.formed, counts.broken, counts.limits), (1, 1, 0));
    assert_eq!(validate(&graph, &counts), 0);
}
