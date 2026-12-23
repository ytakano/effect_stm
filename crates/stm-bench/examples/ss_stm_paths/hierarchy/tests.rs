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
    for (method, _) in METHODS
        .iter()
        .chain(FOLLOWUP)
        .chain(REFINE)
        .chain(THRESHOLD)
    {
        let mut states = [Selector {
            route: Route::Patient,
            ..Default::default()
        }; 7];
        for load in ["private", "four", "striped", "delay"] {
            let s = Stage {
                attempts: ATTEMPTS,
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

#[test]
fn only_severe_contention_can_skip_the_second_window() {
    for (m, _) in FOLLOWUP.iter().chain(REFINE).filter(|(m, _)| m.confirms()) {
        for conflicts in [63, 64, 127, 128, 256] {
            let mut counts = Decisions::default();
            let mut s = Selector::default();
            s.enter(*m, conflicts, ATTEMPTS, &mut counts);
            let early =
                matches!(m, Method::Surge | Method::Combined | Method::Steady) && conflicts >= 128;
            assert_eq!(counts.fast, usize::from(early));
            if early {
                assert_eq!(s.route, Route::Wide);
                assert!(!s.pending_high);
            } else {
                assert_eq!(s.route, Route::Direct);
                assert_eq!(s.pending_high, conflicts >= 64);
                s.enter(*m, 96, ATTEMPTS, &mut counts);
                assert_eq!(s.route == Route::Wide, conflicts >= 64);
                assert_eq!(counts.fast, 0);
            }
        }
    }
}

#[test]
fn surge_threshold_changes_only_first_window_entry() {
    for (method, limit) in [
        (Method::Surge, 128),
        (Method::Surge160, 160),
        (Method::Surge192, 192),
    ] {
        assert!(method.confirms());
        let mut s = Selector::default();
        let mut counts = Decisions::default();
        s.enter(method, limit, ATTEMPTS, &mut counts);
        assert_eq!(s.route, Route::Wide);
        assert!(!s.pending_high);
        assert_eq!(counts.fast, 1);

        // A second high window is ordinary confirmation even at the fast threshold.
        for (second, route) in [(95, Route::Nearby), (96, Route::Wide), (limit, Route::Wide)] {
            let mut s = Selector::default();
            let mut counts = Decisions::default();
            s.enter(method, limit - 1, ATTEMPTS, &mut counts);
            assert_eq!(s.route, Route::Direct);
            assert!(s.pending_high);
            s.enter(method, second, ATTEMPTS, &mut counts);
            assert_eq!(s.route, route);
            assert!(!s.pending_high);
            assert_eq!(counts.fast, 0);
        }
    }
}

#[test]
fn quiet_pairs_trigger_exit_only_in_the_selected_methods() {
    for (method, _) in FOLLOWUP
        .iter()
        .chain(REFINE)
        .chain(THRESHOLD)
        .filter(|(m, _)| m.confirms())
    {
        for (conflicts, grouped, pairs, withdrawals, eligible) in [
            (15, 64, 64, 15, true),
            (16, 64, 64, 0, false),
            (0, 64, 64, 16, false),
            (0, 64, 63, 0, false),
            (0, 0, 0, 0, false),
        ] {
            let mut counts = Decisions::default();
            let mut s = Selector {
                route: Route::Wide,
                ..Default::default()
            };
            s.feedback(*method, conflicts, grouped, pairs, withdrawals, &mut counts);
            let leave = eligible && matches!(method, Method::Exit | Method::Combined);
            assert_eq!(s.route == Route::Direct, leave);
            assert_eq!(counts.exits, usize::from(leave));
            if leave {
                assert!(!s.quiet && !s.pending_high);
                s.enter(*method, 64, ATTEMPTS, &mut counts);
                assert_eq!(s.route, Route::Direct);
            }
        }
    }
}

#[test]
fn steady_forgets_interrupted_pairs_and_resets_on_exit() {
    let mut s = Selector {
        route: Route::Wide,
        ..Default::default()
    };
    let mut counts = Decisions::default();
    for (pairs, pending) in [(64, true), (63, false), (64, true), (64, false)] {
        s.feedback(Method::Steady, 0, 64, pairs, 0, &mut counts);
        assert_eq!(s.pending_pair, pending);
    }
    assert_eq!(counts.exits, 1);
    assert_eq!(s, Selector::default());
    s.enter(Method::Steady, 128, ATTEMPTS, &mut counts);
    s.feedback(Method::Steady, 0, 0, 0, 0, &mut counts);
    s.feedback(Method::Steady, 0, 1, 1, 0, &mut counts);
    assert_eq!(counts.exits, 1);
    assert_eq!(s, Selector::default());
}

#[test]
fn normalized_gate_and_learned_reentry_are_budget_local() {
    for attempts in [4, 8, 16] {
        let gate = attempts as usize * 16;
        for conflicts in [gate - 1, gate] {
            for method in [Method::Ratio, Method::Learn] {
                let mut counts = Decisions::default();
                let mut s = Selector::default();
                s.enter(method, conflicts, attempts, &mut counts);
                assert_eq!(counts.fast, usize::from(conflicts == gate));
                assert_eq!(s.route == Route::Wide, conflicts == gate);
                assert_eq!((counts.adjusted, counts.changed), (0, 0));
            }
        }
    }
    let mut s = Selector {
        pending_high: true,
        ..Default::default()
    };
    let mut counts = Decisions::default();
    s.history.learn(128, 0, 0);
    s.enter(Method::Learn, 48, 4, &mut counts);
    assert_eq!(s.route, Route::Wide);
    assert!(!s.pending_high);
    assert_eq!((counts.fast, counts.adjusted, counts.changed), (1, 1, 1));
}

// Each group describes a number of requests and their conflicts per request.
fn direct_window(limit: u32, groups: &[(usize, u32)]) -> (usize, [Outcome; budget::DIRECT]) {
    let mut per_request = [0; budget::DIRECT];
    let mut start = 0;
    for &(n, conflicts) in groups {
        assert!(conflicts <= limit);
        per_request[start..start + n].fill(conflicts);
        start += n;
    }
    let conflicts: usize = per_request.iter().map(|&n| n as usize).sum();
    let reports = per_request.map(|n| Report {
        attempts: (n + 1).min(limit),
        conflicts: n,
        result: if n == limit {
            Err(Error::RetryLimit {
                last: ConflictReason::Read,
            })
        } else {
            Ok(batch::Receipt { before: 0, x: 0 })
        },
    });
    (conflicts, reports)
}

#[test]
fn pressure_uses_request_counts_only_on_the_first_high_window() {
    use Route::*;
    let check = |limit: u32, groups: &[(usize, u32)], loss: bool, breadth: bool| {
        let (conflicts, reports) = direct_window(limit, groups);
        for (method, fast) in [(Method::Loss, loss), (Method::Breadth, breadth)] {
            assert!(method.confirms());
            let mut s = Selector::default();
            let mut counts = Decisions::default();
            s.enter_pressure(method, conflicts, &reports, &mut counts);
            assert_eq!(s.route, if fast { Wide } else { Direct });
            assert_eq!(s.pending_high, !fast && conflicts >= 64);
            assert_eq!(counts.fast, usize::from(fast));

            let mut pending = Selector {
                pending_high: true,
                ..Selector::default()
            };
            let mut counts = Decisions::default();
            pending.enter_pressure(method, conflicts, &reports, &mut counts);
            assert_eq!(
                pending.route,
                match conflicts {
                    0..64 => Direct,
                    64..96 => Nearby,
                    _ => Wide,
                }
            );
            assert!(!pending.pending_high);
            assert_eq!(counts.fast, 0);
        }
    };
    // Both counts qualify, but 63 conflicts do not trigger the extra scan.
    check(4, &[(8, 4), (10, 3), (1, 1)], false, false);
    check(4, &[(8, 4), (10, 3), (1, 2)], true, true);
    // Identical totals of 64 can represent concentrated or widespread retries.
    check(8, &[(7, 8), (2, 4)], false, false);
    check(8, &[(8, 8)], true, false);
    check(8, &[(1, 8), (14, 4)], false, false);
    check(8, &[(16, 4)], false, true);
    check(16, &[(4, 16)], false, false);
    check(8, &[(8, 8), (8, 4)], true, true);
}

#[test]
fn deep_and_uniform_match_loss_for_small_budgets() {
    for limit in [4, 8] {
        for n in 0..=budget::DIRECT {
            let (c, reports) = direct_window(limit, &[(n, limit), (budget::DIRECT - n, limit - 1)]);
            let mut baseline = Selector::default();
            baseline.enter_pressure(Method::Loss, c, &reports, &mut Decisions::default());
            for m in [Method::Deep, Method::Uniform] {
                let mut s = Selector::default();
                let mut counts = Decisions::default();
                s.enter_loss_variant(m, c, &reports, || unreachable!(), &mut counts);
                assert_eq!(s, baseline);
                assert_eq!((counts.adjusted, counts.changed), (1, 0));
            }
        }
    }
}

#[test]
fn recovered_requests_and_recency_change_only_the_first_window() {
    use Method::*;
    let check = |m: Method, a: u32, groups: &[(usize, u32)], fast: bool, changed: bool| {
        let (c, reports) = direct_window(a, groups);
        let mut s = Selector::default();
        let mut counts = Decisions::default();
        s.enter_loss_variant(m, c, &reports, || unreachable!(), &mut counts);
        assert_eq!(s.route, if fast { Route::Wide } else { Route::Direct });
        assert_eq!(s.pending_high, !fast && c >= 64);
        assert_eq!(
            (counts.fast, counts.adjusted, counts.changed),
            (usize::from(fast), 1, usize::from(changed))
        );
    };
    check(Deep, 16, &[(8, 11), (1, 7)], false, false);
    check(Deep, 16, &[(8, 12)], true, true);
    check(Deep, 16, &[(6, 16)], false, false);
    check(Deep, 16, &[(7, 16), (1, 8)], true, true);
    check(Uniform, 16, &[(8, 8)], true, true);
    check(Uniform, 16, &[(7, 8), (2, 4)], false, false);
    check(Recent, 8, &[(8, 8)], false, true);
    check(Recent, 8, &[(8, 0), (4, 8), (4, 0), (4, 8)], true, false);
    check(Recent, 16, &[(8, 4), (16, 0), (4, 8)], true, true);
    check(Recent, 16, &[(7, 4), (1, 3), (16, 0), (4, 8)], false, false);
    check(Recent, 16, &[(8, 4), (1, 8), (15, 0), (3, 8)], false, false);
}

#[test]
fn candidates_skip_partial_quiet_and_confirmed_windows() {
    for m in [
        Method::Deep,
        Method::Uniform,
        Method::Recent,
        Method::Queued,
    ] {
        assert!(m.confirms() && m.loss_variant());
        let mut counts = Decisions::default();
        let mut s = Selector {
            pending_high: true,
            ..Default::default()
        };
        let (c, reports) = direct_window(8, &[(8, 8)]);
        s.enter_loss_variant(m, c, &reports[..31], || unreachable!(), &mut counts);
        assert!(s.pending_high && s.route == Route::Direct);
        s.enter_loss_variant(m, c, &reports, || unreachable!(), &mut counts);
        assert!(!s.pending_high && s.route == Route::Nearby);
        let (c, reports) = direct_window(8, &[]);
        let mut s = Selector {
            pending_high: true,
            ..Default::default()
        };
        s.enter_loss_variant(m, c, &reports, || unreachable!(), &mut counts);
        assert_eq!(s, Selector::default());
        assert_eq!((counts.fast, counts.adjusted, counts.changed), (0, 0, 0));
    }
}

#[test]
fn queued_can_enter_after_a_high_window_without_overriding_confirmation() {
    let mut counts = Decisions::default();
    let mut s = Selector::default();
    let (high, reports) = direct_window(8, &[(16, 4)]);
    s.enter_loss_variant(Method::Queued, high, &reports, || 3, &mut counts);
    assert!(s.pending_high);
    let (low, reports) = direct_window(8, &[(1, 1)]);
    s.enter_loss_variant(Method::Queued, low, &reports, || 4, &mut counts);
    assert_eq!(s.route, Route::Wide);
    assert!(!s.pending_high);
    assert_eq!((counts.fast, counts.adjusted, counts.changed), (1, 2, 1));
    for _ in 0..2 {
        s.feedback(Method::Queued, 0, 0, 0, 0, &mut counts);
    }
    assert_eq!(s, Selector::default());
    let (c, reports) = direct_window(8, &[(8, 8)]);
    s.enter_loss_variant(Method::Queued, c, &reports, || unreachable!(), &mut counts);
    assert_eq!(s.route, Route::Wide);
    assert_eq!((counts.fast, counts.adjusted, counts.changed), (2, 3, 1));
}

#[test]
fn retry_limits_apply_to_every_route_and_partial_group() {
    for attempts in [4, 8, 16] {
        for &(method, _) in budget::METHODS
            .iter()
            .chain(budget::PRESSURE)
            .chain(budget::LOSS_A)
            .chain(budget::LOSS_B)
            .chain(budget::LOSS_C)
        {
            let mut selectors = [Selector::default(); 5];
            for phase in 0..5 {
                let s = Stage {
                    attempts,
                    workers: 5,
                    load: "change",
                    phase,
                    round: 20,
                    windows: 4,
                };
                let r = measure::<false>(s, method, &mut selectors);
                assert!(r.attempts <= u64::from(attempts) * 5 * 4 * WINDOW as u64);
                assert!(r.decisions.changed <= r.decisions.adjusted);
                assert!(r.decisions.adjusted * budget::DIRECT <= r.direct);
            }
        }
    }
}
