use super::*;
use stm::{Attempt, ConflictReason, Fault};

#[test]
fn entry_escalation_and_two_quiet_windows() {
    use Route::*;
    let mut s = Selector::default();
    for (conflicts, grouped, withdrawn, want) in [
        (127, 0, 0, Direct),
        (128, 0, 0, Nearby),
        (0, 0, 32, Wide),
        (0, 64, 16, Patient),
        (0, 64, 3, Wide),
        (0, 0, 0, Wide),
        (0, 32, 0, Wide),
        (0, 0, 0, Wide),
        (0, 0, 0, Direct),
        (256, 0, 0, Wide),
    ] {
        s.advance(conflicts, grouped, withdrawn, false);
        assert_eq!(s.route, want);
    }
    for (n, want) in [(55, Direct), (56, Nearby), (79, Nearby), (80, Wide)] {
        let mut s = Selector::default();
        s.advance(n, 0, 0, true);
        assert_eq!(s.route, want);
    }
}

#[test]
fn independent_workers_recover_and_partial_groups_replay() {
    for (method, _) in METHODS {
        let mut states = [Selector {
            route: Route::Patient,
            ..Default::default()
        }; 7];
        for load in ["private", "four", "striped", "delay"] {
            let s = Stage {
                workers: 7,
                load,
                phase: 0,
                round: 1,
                windows: 4,
            };
            let r = measure::<true>(s, *method, &mut states);
            assert_eq!(r.stats.successes + r.stats.exhausted, 7 * 4 * WINDOW);
            assert!(r.p95 <= r.p99);
            if load == "private" {
                assert_eq!(r.stats.exhausted, 0);
                assert_eq!(r.batches, 0);
                if method.adaptive() {
                    assert_eq!(r.direct, 7 * 2 * WINDOW);
                    assert!(states.iter().all(|s| s.route == Route::Direct));
                }
            }
        }
    }
}

#[test]
fn every_logical_population_covers_the_tail() {
    for p in 1..=512 {
        let index = index::Index::default();
        let search = Search {
            hint: p % 2 == 0,
            fanout: [4; 5],
            depth: 5,
            take: 3,
            cursor: p - 1,
        };
        if p > 1 {
            index.publish(p - 1, search.hint);
        }
        let mut peers = [0; 7];
        let mut probes = Probes::default();
        let n = index.gather::<true>(0, p, search, &mut peers, &mut probes);
        assert_eq!(n, usize::from(p > 1));
        assert_eq!(peers[0], p - 1);
        assert!(index.empty() && probes.words <= p.div_ceil(64) && probes.levels <= 5);
    }
}

// Exercise operation boundaries in the real SS-STM backend. The only
// mutable observation is the hot cell. Each read therefore witnesses the
// entire snapshot, even for a transaction that will later lose its CAS.
#[test]
fn direct_and_combined_prefixes_never_expose_an_intermediate_step() {
    for schedule in (0u32..64).filter(|m| m.count_ones() == 3) {
        let store = SsStm::init([0, 7]);
        let mut a = SsStm::scratch::<2, 1>();
        let mut b = SsStm::scratch::<2, 1>();
        let mut tx = [
            Some(SsStm::begin(&store, &mut a).unwrap()),
            Some(SsStm::begin(&store, &mut b).unwrap()),
        ];
        let mut stage = [0; 2];
        let mut snapshot = [0; 2];
        let mut committed = 0;
        for turn in 0..6 {
            let id = ((schedule >> turn) & 1) as usize;
            let t = tx[id].as_mut().unwrap();
            // For sums 0,1 and a starting value of zero the pair adds
            // two. The single request with sum 1 adds two as well.
            let apply = |v: u32| {
                let step = |x: u32, s: u32| x + 1 + ((x + s) % 65521 & 1);
                if id == 0 {
                    step(v, 1)
                } else {
                    step(step(v, 0), 1)
                }
            };
            match stage[id] {
                0 => {
                    t.prefetch_reads(&[0, 1]);
                    snapshot[id] = t.read(0).unwrap();
                    assert_eq!(snapshot[id], committed);
                }
                1 => {
                    assert_eq!(t.read(1), Ok(7));
                    t.write(0, apply(snapshot[id])).unwrap();
                }
                _ => {
                    let result = tx[id].take().unwrap().commit();
                    if snapshot[id] == committed {
                        result.unwrap();
                        committed = apply(committed);
                    } else {
                        assert_eq!(result, Err(Fault::Conflict(ConflictReason::WriteLock)));
                    }
                }
            }
            stage[id] += 1;
            let mut observer = SsStm::scratch::<1, 0>();
            let mut read = SsStm::begin(&store, &mut observer).unwrap();
            assert_eq!(read.read(0), Ok(committed));
            read.abort();
        }
        drop(tx);
        assert_eq!(SsStm::into_values(store), [committed, 7]);
    }
}

#[test]
fn short_confirm_requires_consecutive_high_windows() {
    for (conflicts, route) in [(64, Route::Nearby), (95, Route::Nearby), (96, Route::Wide)] {
        let mut s = Selector::default();
        for n in [96, 63, 64] {
            s.confirm(n);
            assert_eq!(s.route, Route::Direct);
        }
        s.confirm(conflicts);
        assert_eq!(s.route, route);
        assert!(!s.pending_high);
    }
}
