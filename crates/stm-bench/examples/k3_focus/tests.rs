use super::*;
use std::panic::catch_unwind;
use stm::ConflictReason;

#[test]
fn generated_bounds_distinguish_reads_and_update_keys() {
    let bank = Bank::<SsStmDouble>::new(initial());
    for (request, bound, key) in [
        (Request::Read, 0, None),
        (Request::Increment, 1, Some(HOT)),
        (Request::Transfer { from: 0, amount: 3 }, 2, Some(HOT)),
    ] {
        assert_eq!(request.write_bound(), bound);
        assert_eq!(bank.key(request), key);
    }
}

fn check_reuse<B: Backend>() {
    let mut image = initial();
    image[HOT] = u32::MAX - 1;
    let group = K3::new(Bank::<B>::new(image), 1, N, 8).unwrap();
    {
        let mut worker = group.worker(0).unwrap();
        let mut cx = bank::Context::new();
        for (amount, expected) in [(2, Err(Error::Arithmetic)), (1, Ok(INITIAL - 1))] {
            let (report, role) = worker.run(&mut cx, Request::Transfer { from: 0, amount }, true);
            assert_eq!(role, Role::Solo);
            assert_eq!(
                (report.result, report.attempts, report.conflicts),
                (expected, 1, 0)
            );
        }
    }
    image[0] -= 1;
    image[HOT] += 1;
    assert_eq!(group.into_adapter().0.into_values(), image);
}

#[test]
fn arithmetic_failure_discards_the_debit_and_preserves_context() {
    check_reuse::<SsStmDouble>();
    check_reuse::<Norec>();
}

#[test]
fn balanced_schedule_and_cli() {
    for launch in 0..4 {
        for (series, latency) in [("latency", true), ("speed", false)] {
            assert_eq!(
                parse([series.into(), launch.to_string().into()].into_iter()),
                Ok((latency, launch))
            );
        }
        let mut positions = [[0; 6]; 6];
        let mut neighbors = [[0; 6]; 6];
        for round in 0..6 {
            let row = order(launch, round);
            assert_eq!(row[0], (round + launch) % 6);
            for (position, &item) in row.iter().enumerate() {
                positions[item][position] += 1;
            }
            for pair in row.windows(2) {
                neighbors[pair[0]][pair[1]] += 1;
            }
        }
        assert_eq!(positions, [[1; 6]; 6]);
        for (a, row) in neighbors.iter().enumerate() {
            for (b, &count) in row.iter().enumerate() {
                assert_eq!(count, i32::from(a != b));
            }
        }
    }
    for args in [
        vec![],
        vec!["speed"],
        vec!["speed", "4"],
        vec!["latency", "-1"],
        vec!["other", "0"],
        vec!["speed", "1", "2"],
    ] {
        assert!(parse(args.into_iter().map(Into::into)).is_err());
    }
}

#[test]
fn read_positions_and_phase_boundaries() {
    for (load, pattern) in [
        (Load::Hot, "UUUUUUUU"),
        (Load::Transfer, "UUUUUUUU"),
        (Load::Mix25, "RUUURUUU"),
        (Load::Mix50, "RURURURU"),
        (Load::Mix75, "RRRURRRU"),
        (Load::Mix87, "RRRRRRRU"),
        (Load::Switch, "UUUUUUUURRRURRRURRRURRRUUUUUUUUU"),
    ] {
        let input = inputs(load, 2, 3, pattern.len());
        for requests in input {
            let actual: String = requests
                .into_iter()
                .map(|r| if r == Request::Read { 'R' } else { 'U' })
                .collect();
            assert_eq!(actual, pattern);
        }
    }
}

fn check_runs<B: Backend, const LATENCY: bool>() {
    let workers = 4;
    let q = 128;
    for ((load, _), eighths) in LOADS.into_iter().zip([8, 8, 6, 4, 2, 1, 5]) {
        let input = inputs(load, workers, 2, q);
        for (mode, _) in MODES {
            let stats = measure::<B, LATENCY>(&input, load, mode, 8);
            assert_eq!(stats.updates, workers * q * eighths / 8);
            assert_eq!(stats.successes + stats.exhausted, workers * q);
            assert!(stats.leaders + stats.joined <= stats.active);
            assert_eq!(stats.worker_ok.len(), workers);
            assert_eq!(stats.worker_update_ok.len(), workers);
            if mode == Mode::Direct || (mode == Mode::Ratio && eighths <= 4) {
                assert_eq!(stats.active, 0);
            }
            let [all, ok, updates] = stats.percentiles;
            assert_eq!(all.is_some(), LATENCY);
            assert_eq!(ok.is_some(), LATENCY && stats.successes != 0);
            assert_eq!(updates.is_some(), LATENCY);
            if eighths == 8 {
                assert_eq!(all, updates);
            }
        }
    }
}

#[test]
fn both_backends_run_every_load_and_mode_under_both_clocks() {
    check_runs::<SsStmDouble, false>();
    check_runs::<Norec, false>();
    check_runs::<SsStmDouble, true>();
    check_runs::<Norec, true>();
}

fn success(value: u32, ns: u64) -> Event {
    Event {
        report: Report {
            result: Ok(value),
            attempts: 1,
            conflicts: 0,
        },
        enabled: false,
        role: Role::Solo,
        elapsed: Duration::from_nanos(ns),
    }
}

fn failed(ns: u64) -> Event {
    Event {
        report: Report {
            result: Err(Error::RetryLimit {
                last: ConflictReason::Validation,
            }),
            attempts: 8,
            conflicts: 8,
        },
        ..success(0, ns)
    }
}

#[test]
fn nearest_rank_pools_workers_and_separates_successes_from_updates() {
    assert_eq!(verify::p99(vec![]), None);
    for (n, expected) in [(1, 1), (99, 99), (100, 99), (101, 100), (200, 198)] {
        assert_eq!(verify::p99((1..=n).rev().collect()), Some(expected));
    }
    let input = inputs(Load::Mix50, 2, 0, 2);
    let sum = initial()[HOT..HOT + 8].iter().sum::<u32>();
    let logs = vec![
        vec![success(sum, 40), failed(80)],
        vec![failed(130), success(INITIAL + 1, 20)],
    ];
    let mut actual = initial();
    actual[HOT] += 1;
    let stats = verify::<true>(&input, &logs, Load::Mix50, Mode::Direct, 8, actual, 270);
    assert_eq!(stats.percentiles, [Some(130), Some(40), Some(80)]);
    assert_eq!(counts(&stats.worker_ok), "1|1");
    assert_eq!(counts(&stats.worker_update_ok), "0|1");
    let logs = vec![vec![failed(1), failed(2)], vec![failed(3), failed(4)]];
    let stats = verify::<true>(&input, &logs, Load::Mix50, Mode::Direct, 8, initial(), 10);
    assert_eq!(stats.percentiles, [Some(4), None, Some(4)]);
}

#[test]
fn rejects_duplicate_receipts_stray_writes_incorrect_budgets_and_activation() {
    let input = inputs(Load::Hot, 2, 0, 1);
    let mut logs = vec![vec![success(INITIAL + 1, 0)], vec![success(INITIAL + 2, 0)]];
    let mut actual = initial();
    actual[HOT] += 2;
    let valid = |logs: &[Vec<Event>], image| {
        catch_unwind(|| verify::<false>(&input, logs, Load::Hot, Mode::Uniform, 8, image, 1))
            .is_ok()
    };
    assert!(valid(&logs, actual));
    logs[1][0] = success(INITIAL + 1, 0);
    assert!(!valid(&logs, actual));
    logs[1][0] = failed(0);
    actual[HOT] -= 1;
    assert!(valid(&logs, actual));
    logs[1][0].report.attempts = 7;
    assert!(!valid(&logs, actual));
    logs[1][0] = failed(0);
    logs[0][0].report.conflicts = 1;
    assert!(!valid(&logs, actual));
    logs[0][0] = success(INITIAL + 1, 0);
    logs[0][0].enabled = true;
    assert!(!valid(&logs, actual));
    logs[0][0].enabled = false;
    actual[N - 1] += 1;
    assert!(!valid(&logs, actual));
}

#[test]
fn reads_must_include_earlier_increments_and_respect_final_value() {
    let input = inputs(Load::Mix50, 1, 0, 3);
    let mut actual = initial();
    let sum = actual[HOT..HOT + 8].iter().sum::<u32>();
    actual[HOT] += 1;
    for delta in 0..=2 {
        let logs = vec![vec![
            success(sum, 0),
            success(INITIAL + 1, 0),
            success(sum + delta, 0),
        ]];
        let result = catch_unwind(|| {
            verify::<false>(&input, &logs, Load::Mix50, Mode::Direct, 8, actual, 1)
        });
        assert_eq!(result.is_ok(), delta == 1);
    }
}

#[test]
fn replay_counts_only_enabled_updates_and_rejects_incorrect_window_transitions() {
    let input = inputs(Load::Mix75, 1, 0, 64);
    let mut logs = vec![(0..64).map(|_| failed(0)).collect::<Vec<_>>()];
    let replay = |events: &[Vec<Event>], mode| {
        verify::<false>(&input, events, Load::Mix75, mode, 8, initial(), 1)
    };
    assert_eq!(replay(&logs, Mode::Ratio).active, 0);
    assert!(catch_unwind(|| replay(&logs, Mode::Uniform)).is_err());
    for event in &mut logs[0][32..] {
        event.enabled = true;
    }
    assert_eq!(replay(&logs, Mode::Uniform).active, 8);
    assert!(catch_unwind(|| replay(&logs, Mode::Ratio)).is_err());
}

#[test]
fn follower_evidence_requires_the_exact_prefix_and_increasing_receipts() {
    let replay = |next: Option<([usize; 2], u32)>| {
        let mut last = Some(10);
        verify::verify_member([0, 2], Some(([0, 2], Some(13))), &mut last);
        verify::verify_member([0, 2, 1], Some(([0, 2, 1], None)), &mut last);
        // Worker 2 rejoins in the next turn after worker 1 exhausted its budget.
        verify::verify_member(
            [0, 2],
            next.map(|(ids, value)| (ids, Some(value))),
            &mut last,
        );
        last
    };
    assert_eq!(replay(Some(([0, 2], 15))), Some(15));
    for invalid in [
        None,
        Some(([0, 1], 15)),
        Some(([0, 2], 13)),
        Some(([0, 2], 12)),
    ] {
        assert!(catch_unwind(|| replay(invalid)).is_err());
    }
}

#[test]
fn transfer_receipts_exclude_exhausted_debits_even_when_the_final_image_matches() {
    let input = inputs(Load::Transfer, 1, 0, 3);
    // Round zero sends 1, 6, 4. The second transfer never commits.
    let mut actual = initial();
    actual[0] -= 5;
    actual[HOT] += 5;
    for debit in [5, 11] {
        let logs = vec![vec![
            success(INITIAL - 1, 0),
            failed(0),
            success(INITIAL - debit, 0),
        ]];
        let result = catch_unwind(|| {
            verify::<false>(&input, &logs, Load::Transfer, Mode::Direct, 8, actual, 1)
        });
        assert_eq!(result.is_ok(), debit == 5);
    }
}
