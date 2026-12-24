//! Large single-store SS-STM open-line benchmark. See bench/polymer.
#![forbid(unsafe_code)]

#[cfg(not(feature = "ss-stm"))]
fn main() {
    eprintln!("Enable ss-stm to benchmark large polymer systems");
}

#[cfg(feature = "ss-stm")]
fn main() {
    large::main()
}

#[cfg(feature = "ss-stm")]
mod large {
    use effect_stm::prelude::*;
    use std::sync::Barrier;
    use std::thread;
    use std::time::Instant;

    const EVENTS: usize = 375_000;
    const PROPOSALS: usize = 4_000_000;

    macro_rules! line {
        ($name:ident,$n:tt) => {
            stm_module! {
                pub mod $name {
                    pub shared { sites: [u32; $n] }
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
        };
    }
    line!(tiny, 2);
    line!(original, 257);
    line!(small, 4096);
    line!(medium, 65536);
    line!(big, 1000000);

    // Rejection sampling on the low 32 bits avoids modulo bias for non-power-of-two edge counts.
    fn proposals(mut seed: u64, sites: u32, count: usize) -> Vec<(u32, u32)> {
        let edges = sites - 1;
        let threshold = edges.wrapping_neg() % edges;
        (0..count)
            .map(|_| {
                loop {
                    seed = seed.wrapping_add(0x9e3779b97f4a7c15);
                    let mut x = seed;
                    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
                    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
                    x ^= x >> 31;
                    if (x as u32) >= threshold {
                        break (x as u32 % edges, u32::from((x >> 32) & 3 != 0));
                    }
                }
            })
            .collect()
    }

    #[derive(Default, Debug)]
    struct Counts {
        requests: usize,
        formed: usize,
        broken: usize,
        limits: usize,
        members: usize,
        leaders: usize,
        conflicts: usize,
    }

    fn measure<const STOP: bool, F: FnMut(u32, u32, &mut Counts) -> Result<u32, Failure>>(
        input: &[(u32, u32)],
        threads: usize,
        worker: impl Fn() -> F + Sync,
    ) -> (Counts, u128) {
        assert!(!STOP || threads == 1);
        assert!(input.len().is_multiple_of(threads));
        let ready = Barrier::new(threads);
        thread::scope(|s| {
            let mut handles = Vec::new();
            for chunk in input.chunks(input.len() / threads) {
                let (ready, worker) = (&ready, &worker);
                handles.push(s.spawn(move || {
                    let mut apply = worker();
                    let mut c = Counts {
                        requests: chunk.len(),
                        ..Counts::default()
                    };
                    ready.wait();
                    let start = Instant::now();
                    for (i, &(index, bond)) in chunk.iter().enumerate() {
                        match apply(index, bond, &mut c) {
                            Ok(0) => (),
                            Ok(1) if bond == 1 => c.formed += 1,
                            Ok(1) => c.broken += 1,
                            Err(Failure::RetryLimit { .. }) => c.limits += 1,
                            other => panic!("invalid rewrite result: {other:?}"),
                        }
                        if STOP && c.formed + c.broken == EVENTS {
                            c.requests = i + 1;
                            break;
                        }
                    }
                    (start, Instant::now(), c)
                }));
            }
            let mut first = None::<Instant>;
            let mut last = None;
            let mut total = Counts::default();
            for h in handles {
                let (start, end, c) = h.join().unwrap();
                first = Some(first.map_or(start, |t| t.min(start)));
                last = last.max(Some(end));
                total.requests += c.requests;
                total.formed += c.formed;
                total.broken += c.broken;
                total.limits += c.limits;
                total.members += c.members;
                total.leaders += c.leaders;
                total.conflicts += c.conflicts;
            }
            if STOP {
                assert_eq!(total.formed + total.broken, EVENTS);
            }
            if threads == 1 {
                assert_eq!(total.limits, 0);
            }
            (total, (last.unwrap() - first.unwrap()).as_nanos())
        })
    }

    fn validate(sites: &[u32], c: &Counts) -> usize {
        assert_eq!(sites[0] & 1, 0);
        assert_eq!(sites.last().unwrap() >> 1, 0);
        let mut bonds = 0;
        for p in sites.windows(2) {
            assert_eq!(p[0] >> 1, p[1] & 1);
            bonds += (p[1] & 1) as usize;
        }
        assert_eq!(bonds + c.broken, c.formed);
        bonds
    }

    fn run<const STOP: bool, const DELEGATE: bool>(n: u32, threads: usize, seed: u64) {
        let input = proposals(seed, n, if STOP { 1_100_000 } else { PROPOSALS });
        macro_rules! bench {
            ($name:ident) => {{
                let db = $name::with_initial($name::Initial {
                    sites: [0; $name::CELLS],
                })
                .unwrap();
                let (c, elapsed) = if DELEGATE {
                    #[cfg(feature = "std")]
                    {
                        use effect_stm::delegation::{Role, Runtime};
                        use effect_stm::dispatch::SharedError;
                        let runtime = Runtime::builder(&db)
                            .max_delegates(threads)
                            .max_attempts(3)
                            .instruction_budget($name::rewrite::K)
                            .build()
                            .unwrap();
                        let store = &db;
                        measure::<STOP, _>(&input, threads, || {
                            let mut worker = runtime.worker().unwrap();
                            move |i, b, counts: &mut Counts| {
                                let call = $name::rewrite::bind(store, i, b).unwrap();
                                let (report, role) = worker.run_report(call).unwrap();
                                counts.members += usize::from(matches!(role, Role::Member(_)));
                                counts.leaders += usize::from(matches!(role, Role::Leader(_)));
                                counts.conflicts += report.conflicts as usize;
                                report.result.map_err(|e| match e {
                                    SharedError::Container(failure) => failure,
                                    SharedError::Stm(effect_stm::Error::RetryLimit { last }) => {
                                        Failure::RetryLimit { last }
                                    }
                                    _ => panic!("unexpected delegated failure: {e:?}"),
                                })
                            }
                        })
                    }
                    #[cfg(not(feature = "std"))]
                    unreachable!()
                } else {
                    measure::<STOP, _>(&input, threads, || {
                        let mut w = db.worker();
                        move |i, b, _: &mut Counts| w.rewrite(i, b)
                    })
                };
                let bonds = validate(&db.into_values().sites, &c);
                let Counts {
                    requests,
                    formed,
                    broken,
                    limits,
                    members,
                    leaders,
                    conflicts,
                } = c;
                let extra = if DELEGATE { ",members,leaders,conflicts" } else { "" };
                let data = if DELEGATE {
                    format!(",{members},{leaders},{conflicts}")
                } else {
                    String::new()
                };
                println!("sites,threads,seed,requests,formed,broken,limits,bonds,elapsed_ns{extra}");
                println!(
                    "{n},{threads},{seed},{requests},{formed},{broken},{limits},{bonds},{elapsed}{data}"
                );
            }};
        }
        match n {
            2 => bench!(tiny),
            257 => bench!(original),
            4096 => bench!(small),
            65536 => bench!(medium),
            1_000_000 => bench!(big),
            _ => unreachable!(),
        }
    }

    pub fn main() {
        let args: Vec<_> = std::env::args().collect();
        assert_eq!(
            args.len(),
            5,
            "polymer_large N THREADS SEED events|scale|delegated"
        );
        let n = args[1].parse().unwrap();
        let threads = args[2].parse().unwrap();
        let seed = args[3].parse().unwrap();
        assert!(matches!(n, 2 | 257 | 4096 | 65536 | 1_000_000));
        assert!(matches!(threads, 1 | 2 | 4 | 8 | 16));
        let mode = match args[4].as_str() {
            "events" if threads == 1 => run::<true, false>,
            "scale" => run::<false, false>,
            #[cfg(feature = "std")]
            "delegated" => run::<false, true>,
            _ => panic!("expected events (single worker) or scale, or delegated with std"),
        };
        // Fixed store initialization and extraction can move entire arrays on this stack.
        thread::Builder::new()
            .stack_size(256 * 1024 * 1024)
            .spawn(move || mode(n, threads, seed))
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(feature = "std")]
    #[test]
    fn delegated_rewrite_recovers_from_invalid_edge() {
        use effect_stm::delegation::{Role, Runtime};
        use effect_stm::dispatch::SharedError;
        let db = tiny::with_initial(tiny::Initial { sites: [0; 2] }).unwrap();
        {
            let runtime = Runtime::builder(&db)
                .max_attempts(3)
                .max_delegates(2)
                .instruction_budget(tiny::rewrite::K)
                .build()
                .unwrap();
            let mut worker = runtime.worker().unwrap();
            let (bad, _) = worker
                .run_report(tiny::rewrite::bind(&db, 1, 1).unwrap())
                .unwrap();
            assert_eq!(
                bad.result,
                Err(SharedError::Stm(effect_stm::Error::OutOfBounds))
            );
            let (good, role) = worker
                .run_report(tiny::rewrite::bind(&db, 0, 1).unwrap())
                .unwrap();
            assert_eq!(good.result, Ok(1));
            assert_eq!(role, Role::Solo);
        }
        assert_eq!(db.into_values().sites, [2, 1]);
    }

    #[test]
    fn serial_matches_independent_edge_states() {
        let input = proposals(47, 4096, 32000);
        let mut expected = [0u32; 4095];
        let mut changes = 0;
        for &(i, bond) in &input {
            let e = &mut expected[i as usize];
            changes += usize::from(*e != bond);
            *e = bond;
        }
        let db = small::with_initial(small::Initial { sites: [0; 4096] }).unwrap();
        let (counts, _) = measure::<false, _>(&input, 1, || {
            let mut w = db.worker();
            move |i, b, _: &mut Counts| w.rewrite(i, b)
        });
        let sites = db.into_values().sites;
        validate(&sites, &counts);
        assert_eq!(counts.requests, input.len());
        assert_eq!(counts.formed + counts.broken, changes);
        for (site, bond) in sites.iter().zip(expected) {
            assert_eq!(site >> 1, bond);
        }
    }

    #[test]
    fn out_of_range_does_not_change_last_site_or_poison_worker() {
        let db = small::with_initial(small::Initial { sites: [0; 4096] }).unwrap();
        let mut w = db.worker();
        assert_eq!(w.rewrite(4095, 1), Err(Failure::Stm(Fault::OutOfBounds)));
        assert_eq!(w.rewrite(4094, 1), Ok(1));
        let mut expected = [0; 4096];
        expected[4094] = 2;
        expected[4095] = 1;
        assert_eq!(db.into_values().sites, expected);
    }

    #[test]
    fn stops_after_changes_even_with_no_ops() {
        let (counts, _) = measure::<true, _>(&vec![(1, 1); 2 * EVENTS + 1], 1, || {
            let mut x = false;
            move |_, _, _: &mut Counts| {
                x = !x;
                Ok(u32::from(x))
            }
        });
        assert_eq!(counts.requests, 2 * EVENTS - 1);
        assert_eq!(counts.formed, EVENTS);
    }
}
