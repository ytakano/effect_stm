//! Direct SS-STM diagnostics for 65,536 or 1,000,000 active sites. Arguments: sites threads seed global|local|striped|read|block|fixed|local_read|striped_read.
#![forbid(unsafe_code)]

#[cfg(not(feature = "ss-stm"))]
fn main() {
    eprintln!("Enable ss-stm to profile polymer updates");
}

#[cfg(feature = "ss-stm")]
fn main() {
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(profile::run)
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(feature = "ss-stm")]
mod profile {
    use effect_stm::prelude::*;
    use std::sync::Barrier;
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

    #[cfg(test)]
    const N: usize = 65536;
    const REQUESTS: usize = 4_000_000;

    fn proposals(
        n: usize,
        mut seed: u64,
        threads: usize,
        mode: &str,
        count: usize,
    ) -> Vec<(u32, u32)> {
        assert!(count.is_multiple_of(threads) && (n / 2).is_multiple_of(threads));
        let pairs = n / 2 / threads;
        let readonly = matches!(mode, "read" | "local_read" | "striped_read");
        let layout = match mode {
            "local_read" => "local",
            "striped_read" => "striped",
            other => other,
        };
        let edges = match layout {
            "global" | "read" => n - 1,
            "block" | "fixed" => n / threads - 1,
            "local" | "striped" => pairs,
            _ => panic!("expected global|local|striped|read|block|fixed|local_read|striped_read"),
        } as u32;
        let threshold = edges.wrapping_neg() % edges;
        (0..count)
            .map(|i| {
                loop {
                    // Reuse the polymer_large SplitMix64 stream and rejection rule.
                    seed = seed.wrapping_add(0x9e3779b97f4a7c15);
                    let mut x = seed;
                    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
                    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
                    x ^= x >> 31;
                    if (x as u32) >= threshold {
                        let k = (x as u32 % edges) as usize;
                        let worker = i / (count / threads);
                        let index = match layout {
                            "local" => 2 * (worker * pairs + k),
                            "striped" => 2 * (k * threads + worker),
                            "block" => worker * (n / threads) + k,
                            "fixed" => worker * (n / threads),
                            _ => k,
                        };
                        break (index as u32, u32::from(!readonly && (x >> 32) & 3 != 0));
                    }
                }
            })
            .collect()
    }

    #[derive(Default)]
    struct Counts {
        formed: usize,
        broken: usize,
        conflicts: usize,
        limits: usize,
    }

    pub fn run() {
        let args: Vec<_> = std::env::args().collect();
        assert_eq!(
            args.len(),
            5,
            "polymer_profile sites threads seed global|local|striped|read|block|fixed|local_read|striped_read"
        );
        let n: usize = args[1].parse().unwrap();
        assert!(matches!(n, 65536 | 1000000));
        let threads: usize = args[2].parse().unwrap();
        assert!(matches!(threads, 1 | 2 | 4 | 8 | 16));
        let seed = args[3].parse().unwrap();
        let mode = args[4].as_str();
        let input = proposals(n, seed, threads, mode, REQUESTS);
        let db = line::with_initial(line::Initial {
            sites: [0; line::CELLS],
        })
        .unwrap();
        let ready = Barrier::new(threads);
        let runs = std::thread::scope(|s| {
            let mut jobs = Vec::new();
            for chunk in input.chunks(REQUESTS / threads) {
                let (db, ready) = (&db, &ready);
                jobs.push(s.spawn(move || {
                    let mut cx = line::Context::<SsStm>::new();
                    let policy = Policy::max_attempts(3)
                        .unwrap()
                        .with_instruction_budget(line::rewrite::K);
                    let mut c = Counts::default();
                    ready.wait();
                    let start = Instant::now();
                    for &(i, bond) in chunk {
                        let report = line::rewrite::bind(db, i, bond)
                            .unwrap()
                            .run(&mut cx, policy);
                        c.conflicts += report.conflicts as usize;
                        match report.result {
                            Ok(0) => (),
                            Ok(1) if bond == 1 => c.formed += 1,
                            Ok(1) => c.broken += 1,
                            Err(Failure::RetryLimit { .. }) => c.limits += 1,
                            other => panic!("invalid rewrite result: {other:?}"),
                        }
                    }
                    (start, Instant::now(), c)
                }));
            }
            jobs.into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Vec<_>>()
        });
        let first = runs.iter().map(|r| r.0).min().unwrap();
        let spread = (runs.iter().map(|r| r.0).max().unwrap() - first).as_nanos();
        let elapsed = (runs.iter().map(|r| r.1).max().unwrap() - first).as_nanos();
        let times = runs.iter().map(|r| (r.1 - r.0).as_nanos());
        let shortest = times.clone().min().unwrap();
        let longest = times.clone().max().unwrap();
        let sum = times.sum::<u128>();
        let formed = runs.iter().map(|r| r.2.formed).sum::<usize>();
        let broken = runs.iter().map(|r| r.2.broken).sum::<usize>();
        let changes = formed + broken;
        let conflicts = runs.iter().map(|r| r.2.conflicts).sum::<usize>();
        let limits = runs.iter().map(|r| r.2.limits).sum::<usize>();
        let sites = db.into_values().sites;
        assert_eq!(sites[0] & 1, 0);
        assert_eq!(sites[n - 1] >> 1, 0);
        let mut bonds = 0;
        for p in sites[..n].windows(2) {
            assert_eq!(p[0] >> 1, p[1] & 1);
            bonds += (p[1] & 1) as usize;
        }
        assert_eq!(bonds + broken, formed);
        if mode != "global" || threads == 1 {
            assert_eq!((conflicts, limits), (0, 0));
        }
        if matches!(mode, "read" | "local_read" | "striped_read") {
            assert_eq!(changes, 0);
        }
        println!(
            "sites,threads,seed,mode,changes,conflicts,limits,bonds,elapsed_ns,min_worker_ns,max_worker_ns,sum_worker_ns,start_spread_ns"
        );
        println!(
            "{n},{threads},{seed},{mode},{changes},{conflicts},{limits},{bonds},{elapsed},{shortest},{longest},{sum},{spread}"
        );
    }

    #[test]
    fn identical_logical_pairs_are_exclusive() {
        for threads in [1, 2, 4, 8, 16] {
            let local = proposals(N, 23, threads, "local", N);
            let striped = proposals(N, 23, threads, "striped", N);
            for (i, ((a, x), (b, y))) in local.into_iter().zip(striped).enumerate() {
                let (a, b) = (a as usize, b as usize);
                assert_eq!((a % 2, b % 2, x), (0, 0, y));
                assert!(a + 1 < N && b + 1 < N);
                let worker = i / (N / threads);
                assert_eq!(a / (N / threads), worker);
                assert_eq!(b / 2 % threads, worker);
                assert_eq!(a / 2 % (N / 2 / threads), b / 2 / threads);
            }
        }
    }

    #[test]
    fn reads_preserve_addresses() {
        for (mode, read) in [
            ("global", "read"),
            ("local", "local_read"),
            ("striped", "striped_read"),
        ] {
            for ((i, _), (j, b)) in proposals(N, 3, 16, mode, N)
                .into_iter()
                .zip(proposals(N, 3, 16, read, N))
            {
                assert!((i as usize) < N - 1);
                assert_eq!((i, 0), (j, b));
            }
        }
    }

    #[test]
    fn blocks_never_share_a_site() {
        for n in [N, line::CELLS] {
            for threads in [1, 2, 4, 8, 16] {
                let width = n / threads;
                let block = proposals(n, 23, threads, "block", N);
                let fixed = proposals(n, 23, threads, "fixed", N);
                for (i, ((a, x), (b, y))) in block.into_iter().zip(fixed).enumerate() {
                    let start = (i / (N / threads)) * width;
                    assert_eq!((b as usize, y), (start, x));
                    assert!((start..start + width - 1).contains(&(a as usize)));
                }
            }
        }
    }
}
