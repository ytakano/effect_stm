//! Short, unpinned throughput comparison, independent of the Linux evaluation CLI.
#![forbid(unsafe_code)]

use std::{
    sync::{Barrier, Mutex},
    thread,
    time::Instant,
};
use stm::{Backend, ConflictReason, Error, Policy, Report};
use stm_backends::{
    Dcotl, Dctl, SsStm, SsStmAdaptive, SsStmBackoff, SsStmBothBackoff, SsStmDouble,
    SsStmDoublePrime, SsStmEarly, SsStmEarlyBackoff, SsStmGrowing, SsStmHistory, SsStmPrime,
    SsStmPrimeTable, SsStmReadBackoff, SsStmWriteBackoff, Tl2,
};
use stm_workloads::explicit::batch;

const N: usize = 1024;
const ATTEMPTS: u32 = 8;
const REQUESTS: usize = 100_000;
// Ramp contention up and down, then switch directly from full to no sharing.
const GROUPS: [usize; 9] = [1, 2, 4, 8, 4, 2, 1, 8, 1];
const LARGE_N: usize = 4096;
const PRIME_CASES: [(usize, usize); 6] = [(8, 8), (16, 1), (16, 4), (16, 8), (16, 16), (18, 18)];

#[derive(Clone, Copy)]
struct Case {
    workers: usize,
    writes: usize,
    shared: bool,
    reasons: bool,
    group: Option<usize>,
}

impl Case {
    fn slot<const CELLS: usize>(self, worker: usize, i: usize) -> usize {
        if let Some(group) = self.group {
            return if i == 0 {
                CELLS / 2 + 64 * (worker / group)
            } else {
                worker * 64 + i
            };
        }
        // Separate private blocks from each other and from store boundaries.
        // The W-W case shares only the first (updated) cell.
        if self.shared && i == 0 {
            512
        } else {
            // Skip the shared block at 512, including its neighbours.
            (worker + 1 + usize::from(worker >= 7)) * 64 + i
        }
    }
}

// Keep early finishers alive until all end timestamps have been recorded.
// Reach the final barrier even if a transaction panics.
struct Finish<'a>(&'a Barrier);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.wait();
    }
}

#[derive(Default)]
struct Limits {
    reads: usize,
    locks: usize,
    validations: usize,
    worst_worker: usize,
    longest_streak: usize,
}

impl Limits {
    // Count the last conflict of failed requests only. A streak must
    // never cross a worker boundary.
    fn observe_worker(&mut self, reports: &[Report<u32>]) {
        let mut total = 0;
        let mut streak = 0;
        for report in reports {
            let Err(Error::RetryLimit { last }) = report.result else {
                streak = 0;
                continue;
            };
            total += 1;
            streak += 1;
            self.longest_streak = self.longest_streak.max(streak);
            match last {
                ConflictReason::Read => self.reads += 1,
                ConflictReason::WriteLock => self.locks += 1,
                ConflictReason::Validation => self.validations += 1,
                _ => panic!("unexpected SS-STM conflict: {last:?}"),
            }
        }
        self.worst_worker = self.worst_worker.max(total);
    }
}

// Reconstruct retry decisions after timing. Reports contain the count of
// conflicts before the sole success (if any), but not each conflict reason.
#[derive(Default)]
struct Replay {
    off: usize,
    write: usize,
    both: usize,
    max_recovery: usize,
}

impl Replay {
    fn worker(&mut self, history: &mut SsStmHistory, reports: &[Report<u32>], private: bool) {
        let mut recovery = 0;
        for report in reports {
            if private && history.score() != 0 {
                recovery += 1;
            }
            for attempt in 1..=report.conflicts {
                history.conflict();
                if attempt < report.attempts {
                    if history.waits_on_read() {
                        self.both += 1;
                    } else if history.waits_on_write() {
                        self.write += 1;
                    } else {
                        self.off += 1;
                    }
                }
            }
            if report.result.is_ok() {
                history.success();
            }
        }
        if private {
            assert_eq!(history.score(), 0);
            self.max_recovery = self.max_recovery.max(recovery);
        }
    }
}

type Context<B> = batch::Context<B, 16, 16>;

fn run<B: Backend>(mut case: Case, round: usize, q: usize) {
    let groups: &[_] = if case.group.is_some() { &GROUPS } else { &[0] };
    let mut contexts: Vec<_> = (0..case.workers).map(|_| Context::<B>::new()).collect();
    let mut histories = vec![SsStmHistory::default(); case.workers];
    for (stage, &group) in groups.iter().enumerate() {
        if group != 0 {
            case.group = Some(group);
            case.shared = group > 1;
        }
        contexts = run_phase::<B, N>(case, round, q, stage, contexts, &mut histories);
    }
}

fn run_phase<B: Backend, const CELLS: usize>(
    case: Case,
    round: usize,
    q: usize,
    stage: usize,
    contexts: Vec<Context<B>>,
    histories: &mut [SsStmHistory],
) -> Vec<Context<B>> {
    let db = batch::Stm::<B>::with_layout(batch::Layout::fixed([0; CELLS])).unwrap();
    let policy = Policy::max_attempts(ATTEMPTS).unwrap();
    let phase = &Barrier::new(case.workers + 1);
    let launch = &Mutex::new(());
    let (elapsed, results) = thread::scope(|scope| {
        // If spawn panics, poisoning keeps the partial team out of the barrier.
        let launching = launch.lock().unwrap();
        let handles: Vec<_> = contexts
            .into_iter()
            .enumerate()
            .map(|(worker, mut cx)| {
                let db = &db;
                scope.spawn(move || {
                    drop(launch.lock().unwrap());
                    let slots: [usize; 16] = std::array::from_fn(|i| case.slot::<CELLS>(worker, i));
                    let at = |i| db.values().at(slots[i]).unwrap();
                    let salts: Vec<_> = (0..q)
                        .map(|i| ((1031 * i + 271 * round + 37 * worker) % 65521) as u32)
                        .collect();
                    let mut reports: Vec<_> = (0..q)
                        .map(|_| Report {
                            result: Err(Error::OutOfBounds),
                            attempts: 0,
                            conflicts: 0,
                        })
                        .collect();
                    phase.wait();
                    phase.wait();
                    let finish = Finish(phase);
                    for (&salt, report) in salts.iter().zip(&mut reports) {
                        macro_rules! execute {
                            ($tx:ident) => {
                                execute!($tx; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15)
                            };
                            ($tx:ident; $($i:literal),+) => {
                                batch::$tx::bind(db, $(at($i)),+, salt, 65520)
                                    .unwrap()
                                    .run(&mut cx, policy)
                            };
                        }
                        *report = match case.writes {
                            0 => execute!(read16),
                            1 => execute!(base),
                            16 => execute!(write16),
                            _ => unreachable!(),
                        };
                    }
                    let end = Instant::now();
                    drop(finish);
                    (end, salts, reports, cx)
                })
            })
            .collect();
        drop(launching);
        phase.wait(); // All workers are ready.
        let begin = Instant::now();
        phase.wait(); // Release all workers.
        phase.wait(); // All workers have finished.
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let end = results.iter().map(|r| r.0).max().unwrap();
        (end.duration_since(begin), results)
    });

    let mut expected = [0u32; CELLS];
    let mut attempts = 0u64;
    let mut exhausted = 0;
    let mut limits = Limits::default();
    let mut contexts = Vec::with_capacity(case.workers);
    let mut replay = Replay::default();
    let adaptive = matches!(
        B::ID,
        SsStmAdaptive::ID
            | SsStmPrime::ID
            | SsStmDouble::ID
            | SsStmDoublePrime::ID
            | SsStmPrimeTable::ID
    );
    for (worker, (_, salts, reports, cx)) in results.into_iter().enumerate() {
        contexts.push(cx);
        if adaptive {
            replay.worker(&mut histories[worker], &reports, !case.shared);
        }
        if case.reasons {
            limits.observe_worker(&reports);
        }
        for (salt, report) in salts.into_iter().zip(reports) {
            attempts += u64::from(report.attempts);
            assert!((1..=ATTEMPTS).contains(&report.attempts));
            if case.group == Some(1) {
                assert_eq!(report.attempts, 1);
                assert!(report.result.is_ok());
            }
            match report.result {
                Ok(x) => {
                    assert_eq!(report.conflicts, report.attempts - 1);
                    assert!(x < 65521);
                    if !case.shared {
                        let sum: u32 = (0..16)
                            .map(|i| expected[case.slot::<CELLS>(worker, i)])
                            .sum();
                        assert_eq!(x, (sum + salt) % 65521);
                    }
                    for i in 0..case.writes {
                        expected[case.slot::<CELLS>(worker, i)] += 1 + (x & 1);
                    }
                }
                Err(Error::RetryLimit { .. }) => {
                    assert_eq!(report.attempts, ATTEMPTS);
                    assert_eq!(report.conflicts, ATTEMPTS);
                    exhausted += 1;
                }
                Err(e) => panic!("{} worker {worker}: {e:?}", B::ID),
            }
        }
    }
    for (i, (actual, want)) in db.into_values().into_iter().zip(expected).enumerate() {
        assert_eq!(actual, want, "{} cell {i}", B::ID);
    }
    if q == REQUESTS {
        let total = case.workers * q;
        let successes = total - exhausted;
        let mut diagnostics = if case.reasons {
            assert_eq!(exhausted, limits.reads + limits.locks + limits.validations);
            format!(
                ",{},{},{},{},{}",
                limits.reads,
                limits.locks,
                limits.validations,
                limits.worst_worker,
                limits.longest_streak
            )
        } else {
            String::new()
        };
        if let Some(group) = case.group {
            diagnostics.push_str(&format!(",{stage},{group}"));
            if adaptive {
                assert_eq!(
                    replay.off + replay.write + replay.both,
                    attempts as usize - total
                );
                let recovery = if case.shared {
                    String::from("NA")
                } else {
                    replay.max_recovery.to_string()
                };
                diagnostics.push_str(&format!(
                    ",{},{},{},{recovery}",
                    replay.off, replay.write, replay.both
                ));
            } else {
                diagnostics.push_str(",NA,NA,NA,NA");
            }
        }
        println!(
            "{round},{},{},{},{},{ATTEMPTS},{total},{successes},{attempts},{exhausted},{},{:.2},{:.8}{diagnostics}",
            B::ID,
            case.workers,
            case.writes,
            case.shared,
            elapsed.as_nanos(),
            successes as f64 / elapsed.as_secs_f64(),
            exhausted as f64 / total as f64
        );
    }
    contexts
}

#[test]
fn limits_count_only_final_failures_and_reset_streaks() {
    let failed = |last| Report {
        result: Err(Error::RetryLimit { last }),
        attempts: ATTEMPTS,
        conflicts: ATTEMPTS,
    };
    let mut limits = Limits::default();
    limits.observe_worker(&[
        failed(ConflictReason::Read),
        Report {
            result: Ok(1),
            attempts: 2,
            conflicts: 1,
        },
        failed(ConflictReason::WriteLock),
        failed(ConflictReason::Read),
    ]);
    limits.observe_worker(&[failed(ConflictReason::Validation)]);
    assert_eq!((limits.reads, limits.locks, limits.validations), (2, 1, 1));
    assert_eq!((limits.worst_worker, limits.longest_streak), (3, 2));
}

#[test]
fn replay_counts_only_retries_but_learns_from_the_last_conflict() {
    let mut replay = Replay::default();
    let mut history = SsStmHistory::default();
    let limit = || Report {
        result: Err(Error::RetryLimit {
            last: ConflictReason::Read,
        }),
        attempts: 8,
        conflicts: 8,
    };
    replay.worker(&mut history, &[limit(), limit()], false);
    assert_eq!((replay.off, replay.write, replay.both), (1, 13, 0));
    assert_eq!(history.score(), 16);
    let successes: [_; 16] = std::array::from_fn(|_| Report {
        result: Ok(0),
        attempts: 1,
        conflicts: 0,
    });
    replay.worker(&mut history, &successes, true);
    assert_eq!(replay.max_recovery, 8);
    assert_eq!(history.score(), 0);
    for _ in 0..31 {
        history.conflict();
    }
    replay.worker(&mut history, &successes, true);
    assert_eq!(replay.max_recovery, 16);
}

fn grouped(workers: usize, group: usize) -> Case {
    Case {
        workers,
        writes: 1,
        shared: group > 1,
        reasons: true,
        group: Some(group),
    }
}

#[test]
fn each_group_shares_only_its_first_cell() {
    fn check<const CELLS: usize>(workers: usize, group: usize) {
        let case = grouped(workers, group);
        let mut counts = [0; CELLS];
        for worker in 0..workers {
            for i in 0..16 {
                counts[case.slot::<CELLS>(worker, i)] += 1;
            }
        }
        for worker in 0..workers {
            assert_eq!(counts[case.slot::<CELLS>(worker, 0)], group);
            for i in 1..16 {
                assert_eq!(counts[case.slot::<CELLS>(worker, i)], 1);
            }
        }
    }
    for group in GROUPS {
        check::<N>(8, group);
    }
    for (workers, group) in PRIME_CASES {
        check::<LARGE_N>(workers, group);
    }
}

fn worker_seed(round: usize, worker: usize) -> u32 {
    // Use two disjoint blocks of 18 seeds per pair of rounds. The second
    // block preserves the low five bits and swaps complementary table rows.
    let odd = round & 1;
    (50 * (round / 2) + 32 * odd + (worker ^ odd)) as u32
}

#[test]
fn seed_schedule_balances_table_rows_and_separates_periods() {
    for (workers, _) in PRIME_CASES {
        for round in 0..10 {
            for worker in 0..workers {
                let seed = worker_seed(round, worker);
                assert_eq!(seed & 31, (worker_seed(round ^ 1, worker) & 31) ^ 1);
                for other in 0..worker {
                    let previous = worker_seed(round, other);
                    assert_ne!(seed % 23, previous % 23);
                    assert_ne!(seed & 31, previous & 31);
                }
            }
        }
    }
}

fn prime_case<B: Backend>(case: Case, round: usize, q: usize) {
    // Restart each case with fresh histories and deterministic worker phases.
    let contexts = (0..case.workers)
        .map(|worker| {
            let mut cx = Context::<B>::new();
            cx.seed_backoff(worker_seed(round, worker));
            cx
        })
        .collect();
    let mut histories = vec![SsStmHistory::default(); case.workers];
    run_phase::<B, LARGE_N>(case, round, q, 0, contexts, &mut histories);
}

fn compare_prime() {
    let engines = [
        prime_case::<SsStmAdaptive>,
        prime_case::<SsStmPrime>,
        prime_case::<SsStmDouble>,
        prime_case::<SsStmDoublePrime>,
        prime_case::<SsStmPrimeTable>,
    ];
    let mut cases = PRIME_CASES;
    for round in 0..10 {
        // Balance positions and ordered neighbour pairs across ten rounds.
        let order = if round < 5 {
            [0, 1, 4, 2, 3]
        } else {
            [3, 2, 4, 1, 0]
        };
        for (workers, group) in cases {
            let case = grouped(workers, group);
            for position in order {
                let engine = engines[(round + position) % engines.len()];
                engine(case, round, 2_000);
                engine(case, round, REQUESTS);
            }
        }
        cases.reverse();
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next();
    let (retry, reasons, staged) = match (mode.as_deref(), args.next()) {
        (None, None) => (false, false, false),
        (Some("--retry"), None) => (true, false, false),
        (Some("--reason"), None) => (true, true, false),
        (Some("--adaptive" | "--prime"), None) => (false, true, true),
        _ => panic!("usage: ss_stm [--retry|--reason|--adaptive|--prime]"),
    };
    let stages = if staged {
        ",stage,group,retry_off,retry_write,retry_both,max_recovery"
    } else {
        ""
    };
    let diagnostics = if reasons {
        ",read_limits,lock_limits,validation_limits,worst_worker_limits,longest_streak"
    } else {
        ""
    };
    println!(
        "round,backend,workers,writes,shared,max_attempts,requests,successes,attempts,exhausted,elapsed_ns,successes_per_s,exhausted_rate{diagnostics}{stages}"
    );
    if mode.as_deref() == Some("--prime") {
        return compare_prime();
    }
    type Engine = fn(Case, usize, usize);
    let engines: &[Engine] = if staged {
        &[
            run::<SsStm>,
            run::<SsStmWriteBackoff>,
            run::<SsStmBothBackoff>,
            run::<SsStmAdaptive>,
        ]
    } else if reasons {
        &[
            run::<SsStm>,
            run::<SsStmGrowing>,
            run::<SsStmBothBackoff>,
            run::<SsStmReadBackoff>,
            run::<SsStmWriteBackoff>,
        ]
    } else if retry {
        &[
            run::<SsStm>,
            run::<SsStmEarly>,
            run::<SsStmBackoff>,
            run::<SsStmEarlyBackoff>,
            run::<SsStmGrowing>,
        ]
    } else {
        &[run::<SsStm>, run::<Tl2>, run::<Dctl>, run::<Dcotl>]
    };
    let cases: &[_] = if staged {
        &[(8, 1, false)]
    } else if retry {
        &[
            (1, 1, false),
            (4, 1, false),
            (2, 1, true),
            (4, 1, true),
            (8, 1, true),
        ]
    } else {
        &[
            (1, 1, false),
            (1, 16, false),
            (1, 0, false),
            (4, 1, false),
            (4, 16, false),
            (4, 0, false),
            (4, 1, true),
        ]
    };
    // For five engines, reverse the second square to balance ordered pairs.
    let rounds = if staged {
        8
    } else if retry {
        10
    } else {
        4
    };
    for round in 0..rounds {
        let order: &[_] = match (retry, round < 5) {
            (false, _) => &[0, 1, 3, 2],
            (true, true) => &[0, 1, 4, 2, 3],
            (true, false) => &[3, 2, 4, 1, 0],
        };
        for &(workers, writes, shared) in cases {
            let case = Case {
                workers,
                writes,
                shared,
                reasons,
                group: staged.then_some(1),
            };
            for &position in order {
                let engine = engines[(round + position) % engines.len()];
                engine(case, round, 2_000);
                engine(case, round, REQUESTS);
            }
        }
    }
}
