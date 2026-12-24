//! Order-preserving scheduling of open-line rewrites. See bench/polymer.
#![forbid(unsafe_code)]

#[cfg(not(feature = "ss-stm"))]
fn main() {
    eprintln!("Enable ss-stm to schedule polymer updates");
}

#[cfg(feature = "ss-stm")]
fn main() {
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(profile::run)
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "ss-stm")]
mod profile {
    use effect_stm::prelude::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    stm_module! {
        pub mod line {
            pub shared { sites: [u32; 1000000] }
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
    use std::thread;

    type Db = line::Stm<SsStm>;
    #[repr(C, align(128))]
    struct Aligned(Db);

    #[derive(Clone, Copy)]
    struct Request {
        id: u32,
        // Pack the edge and proposed bond into a single word.
        bits: u32,
    }
    impl Request {
        fn edge(self) -> usize {
            (self.bits >> 1) as usize
        }
    }

    fn proposals(n: usize, mut seed: u64, count: u32) -> Vec<Request> {
        assert!(count < 1 << 31);
        let edges = (n - 1) as u32;
        let threshold = edges.wrapping_neg() % edges;
        (0..count)
            .map(|id| {
                loop {
                    seed = seed.wrapping_add(0x9e3779b97f4a7c15);
                    let mut x = seed;
                    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
                    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
                    x ^= x >> 31;
                    if x as u32 >= threshold {
                        let bits = ((x as u32 % edges) << 1) | u32::from((x >> 32) & 3 != 0);
                        break Request { id, bits };
                    }
                }
            })
            .collect()
    }

    // Each worker sees requests in increasing ID order. In global mode,
    // different workers can touch the same edge. Issue tickets in input order.
    struct Turns {
        ordinal: Vec<u32>,
        next: Vec<AtomicU32>,
    }
    impl Turns {
        fn new(n: usize, input: &[Request]) -> Self {
            let mut seen = vec![0; n - 1];
            let ordinal = input
                .iter()
                .map(|r| {
                    let slot = &mut seen[r.edge()];
                    let old = *slot;
                    *slot += 1;
                    old
                })
                .collect();
            let next = (1..n).map(|_| AtomicU32::new(0)).collect();
            Self { ordinal, next }
        }
        fn wait(&self, r: Request) -> (&AtomicU32, u32) {
            let slot = &self.next[r.edge()];
            let ticket = self.ordinal[r.id as usize];
            if slot.load(Ordering::Acquire) != ticket {
                let since = Instant::now();
                while slot.load(Ordering::Acquire) != ticket {
                    assert!(since.elapsed().as_secs() < 5, "stalled predecessor");
                    thread::yield_now();
                }
            }
            (slot, ticket + 1)
        }
    }

    fn owner(edge: usize, n: usize, workers: usize, aligned: bool) -> usize {
        // Assign a full 16-cell line according to its midpoint.
        let position = if aligned { (edge & !15) + 8 } else { edge };
        position * workers / n
    }

    type Buckets = Vec<Vec<Request>>;
    fn split(input: &[Request], n: usize, workers: usize, aligned: bool) -> Buckets {
        let cap = input.len() / workers;
        let mut rows: Buckets = (0..workers)
            .map(|_| Vec::with_capacity(cap + cap / 16))
            .collect();
        for &r in input {
            rows[owner(r.edge(), n, workers, aligned)].push(r);
        }
        rows
    }

    #[derive(Default)]
    struct Output {
        // Pack the original ID and change flag for off-clock checking.
        results: Vec<u32>,
        conflicts: u64,
        resubmits: usize,
    }

    fn execute(
        db: &Db,
        requests: impl Iterator<Item = Request>,
        capacity: usize,
        turns: Option<&Turns>,
    ) -> Output {
        let mut cx = line::Context::<SsStm>::new();
        let policy = Policy::max_attempts(3)
            .unwrap()
            .with_instruction_budget(line::rewrite::K);
        let mut out = Output {
            results: Vec::with_capacity(capacity),
            ..Output::default()
        };
        for r in requests {
            let grant = turns.map(|t| t.wait(r));
            let mut retries = 0;
            let change = loop {
                let report = line::rewrite::bind(db, r.bits >> 1, r.bits & 1)
                    .unwrap()
                    .run(&mut cx, policy);
                out.conflicts += u64::from(report.conflicts);
                match report.result {
                    Ok(v @ 0..=1) => break v,
                    Err(Failure::RetryLimit { .. }) if retries < 1024 => {
                        retries += 1;
                        out.resubmits += 1;
                        if retries >= 8 {
                            thread::yield_now();
                        }
                    }
                    other => panic!("request {} failed: {other:?}", r.id),
                }
            };
            if let Some((slot, next)) = grant {
                slot.store(next, Ordering::Release);
            }
            out.results.push((r.id << 1) | change);
        }
        out
    }

    fn parallel<T: Send>(workers: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
        thread::scope(|s| {
            let f = &f;
            let jobs = (0..workers)
                .map(|i| s.spawn(move || f(i)))
                .collect::<Vec<_>>();
            jobs.into_iter().map(|h| h.join().unwrap()).collect()
        })
    }

    fn benchmark(
        db: &Db,
        input: &[Request],
        n: usize,
        workers: usize,
        mode: &str,
    ) -> (Vec<Output>, u128, u128) {
        let start = Instant::now();
        let mut rows = Vec::new();
        let mut turns = None;
        let chunk = input.len().div_ceil(workers);
        match mode {
            "serial" => assert_eq!(workers, 1),
            "global" => turns = Some(Turns::new(n, input)),
            "static" | "aligned" => rows.push(split(input, n, workers, mode == "aligned")),
            "distributed" => {
                rows = parallel(workers, |i| {
                    split(
                        &input[(i * chunk).min(input.len())..((i + 1) * chunk).min(input.len())],
                        n,
                        workers,
                        true,
                    )
                })
            }
            _ => panic!("expected serial|global|static|aligned|distributed"),
        }
        let ready = Instant::now();
        let outputs = if mode == "serial" {
            vec![execute(db, input.iter().copied(), input.len(), None)]
        } else if mode == "global" {
            parallel(workers, |i| {
                let stream = input
                    .chunks(128)
                    .skip(i)
                    .step_by(workers)
                    .flatten()
                    .copied();
                execute(db, stream, chunk + 128, turns.as_ref())
            })
        } else {
            parallel(workers, |i| {
                let size = rows.iter().map(|r| r[i].len()).sum();
                execute(
                    db,
                    rows.iter().flat_map(|r| r[i].iter().copied()),
                    size,
                    None,
                )
            })
        };
        drop((turns, rows));
        (
            outputs,
            (ready - start).as_nanos(),
            ready.elapsed().as_nanos(),
        )
    }

    fn check(input: &[Request], sites: &[u32], outputs: &[Output]) -> (usize, usize) {
        let mut flags = vec![2u8; input.len()];
        for &v in outputs.iter().flat_map(|o| &o.results) {
            let flag = &mut flags[(v >> 1) as usize];
            assert_eq!(*flag, 2, "duplicate ID");
            *flag = (v & 1) as u8;
        }
        let mut edges = vec![0u32; sites.len() - 1];
        let (mut formed, mut broken) = (0, 0);
        for (r, flag) in input.iter().zip(flags) {
            let edge = &mut edges[r.edge()];
            let new = r.bits & 1;
            assert_eq!(flag, u8::from(*edge != new), "ID {}", r.id);
            if flag == 1 {
                if new == 1 { formed += 1 } else { broken += 1 }
            }
            *edge = new;
        }
        for (i, &value) in sites.iter().enumerate() {
            let left = if i == 0 { 0 } else { edges[i - 1] };
            let right = edges.get(i).copied().unwrap_or(0);
            assert_eq!(value, left | right << 1, "site {i}");
        }
        (formed, broken)
    }

    fn trial(n: usize, workers: usize, seed: u64, mode: &str, count: u32) {
        let input = proposals(n, seed, count);
        let db = Aligned(
            line::with_initial(line::Initial {
                sites: [0; line::CELLS],
            })
            .unwrap(),
        );
        assert_eq!(
            size_of::<Db>(),
            size_of::<<SsStm as Backend>::Store<{ line::CELLS }>>()
        );
        assert_eq!(
            SsStm::cell_offsets::<{ line::CELLS }>(0),
            Some((0, Some(4)))
        );
        assert_eq!(
            SsStm::cell_offsets::<{ line::CELLS }>(1),
            Some((8, Some(12)))
        );
        assert_eq!(std::ptr::from_ref(&db.0).addr() % 128, 0);
        let (outputs, schedule, execution) = benchmark(&db.0, &input, n, workers, mode);
        let conflicts = outputs.iter().map(|o| o.conflicts).sum::<u64>();
        let resubmits = outputs.iter().map(|o| o.resubmits).sum::<usize>();
        let (formed, broken) = check(&input, &db.0.into_values().sites, &outputs);
        let total = schedule + execution;
        println!(
            "sites,threads,seed,mode,requests,formed,broken,conflicts,resubmits,schedule_ns,execute_ns,total_ns"
        );
        println!(
            "{n},{workers},{seed},{mode},{count},{formed},{broken},{conflicts},{resubmits},{schedule},{execution},{total}"
        );
    }

    pub fn run() {
        let args: Vec<_> = std::env::args().collect();
        assert_eq!(args.len(), 5, "sites threads seed mode");
        let n = args[1].parse().unwrap();
        let workers = args[2].parse().unwrap();
        assert!(matches!(n, 4096 | 65536 | 1_000_000));
        assert!(matches!(workers, 1 | 2 | 4 | 8 | 16));
        trial(n, workers, args[3].parse().unwrap(), &args[4], 4_000_000);
    }

    #[test]
    fn ownership_keeps_boundary_edges_and_aligns_lines() {
        assert_eq!(owner(62_499, 1_000_000, 16, false), 0);
        assert_eq!(owner(62_500, 1_000_000, 16, false), 1);
        assert_eq!(owner(62_495, 1_000_000, 16, true), 0);
        assert_eq!(owner(62_496, 1_000_000, 16, true), 1);
        for i in (0..1_000_000).step_by(16) {
            let worker = owner(i, 1_000_000, 16, true);
            assert!(worker < 16);
            assert_eq!(worker, owner(i + 15, 1_000_000, 16, true));
        }
    }

    #[test]
    fn every_mode_preserves_each_outcome_and_site() {
        thread::Builder::new()
            .stack_size(512 * 1024 * 1024)
            .spawn(|| {
                trial(4096, 1, 11, "serial", 32771);
                trial(4096, 4, 11, "distributed", 2);
                for mode in ["global", "static", "aligned", "distributed"] {
                    trial(4096, 4, 11, mode, 32771);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    #[should_panic(expected = "duplicate ID")]
    fn duplicate_result_is_rejected_even_if_final_state_matches() {
        let input = [Request { id: 0, bits: 1 }, Request { id: 1, bits: 1 }];
        let results = Output {
            results: vec![1, 1],
            ..Output::default()
        };
        check(&input, &[2, 1], &[results]);
    }
}
