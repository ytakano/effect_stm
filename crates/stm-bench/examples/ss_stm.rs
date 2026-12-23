//! Short, unpinned throughput comparison, independent of the Linux evaluation CLI.
#![forbid(unsafe_code)]

use std::{
    sync::{Barrier, Mutex},
    thread,
    time::Instant,
};
use stm::{Backend, ConflictReason, Error, Policy, Report};
use stm_backends::{
    Dcotl, Dctl, SsStm, SsStmBackoff, SsStmBothBackoff, SsStmEarly, SsStmEarlyBackoff,
    SsStmGrowing, SsStmReadBackoff, SsStmWriteBackoff, Tl2,
};
use stm_workloads::explicit::batch;

const N: usize = 1024;
const ATTEMPTS: u32 = 8;
const REQUESTS: usize = 100_000;

#[derive(Clone, Copy)]
struct Case {
    workers: usize,
    writes: usize,
    shared: bool,
    reasons: bool,
}

impl Case {
    fn slot(self, worker: usize, i: usize) -> usize {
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

fn run<B: Backend>(case: Case, round: usize, q: usize) {
    let db = batch::Stm::<B>::with_layout(batch::Layout::fixed([0; N])).unwrap();
    let policy = Policy::max_attempts(ATTEMPTS).unwrap();
    let phase = &Barrier::new(case.workers + 1);
    let launch = &Mutex::new(());
    let (elapsed, results) = thread::scope(|scope| {
        // If spawn panics, poisoning keeps the partial team out of the barrier.
        let launching = launch.lock().unwrap();
        let handles: Vec<_> = (0..case.workers)
            .map(|worker| {
                let db = &db;
                scope.spawn(move || {
                    drop(launch.lock().unwrap());
                    let mut cx = batch::Context::<B, 16, 16>::new();
                    let at = |i| db.values().at(case.slot(worker, i)).unwrap();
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
                    (end, salts, reports)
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

    let mut expected = [0u32; N];
    let mut attempts = 0u64;
    let mut exhausted = 0;
    let mut limits = Limits::default();
    for (worker, (_, salts, reports)) in results.into_iter().enumerate() {
        if case.reasons {
            limits.observe_worker(&reports);
        }
        for (salt, report) in salts.into_iter().zip(reports) {
            attempts += u64::from(report.attempts);
            assert!((1..=ATTEMPTS).contains(&report.attempts));
            match report.result {
                Ok(x) => {
                    assert_eq!(report.conflicts, report.attempts - 1);
                    assert!(x < 65521);
                    if !case.shared {
                        let sum: u32 = (0..16).map(|i| expected[case.slot(worker, i)]).sum();
                        assert_eq!(x, (sum + salt) % 65521);
                    }
                    for i in 0..case.writes {
                        expected[case.slot(worker, i)] += 1 + (x & 1);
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
        let diagnostics = if case.reasons {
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

fn main() {
    let mut args = std::env::args().skip(1);
    let (retry, reasons) = match (args.next().as_deref(), args.next()) {
        (None, None) => (false, false),
        (Some("--retry"), None) => (true, false),
        (Some("--reason"), None) => (true, true),
        _ => panic!("usage: ss_stm [--retry|--reason]"),
    };
    let diagnostics = if reasons {
        ",read_limits,lock_limits,validation_limits,worst_worker_limits,longest_streak"
    } else {
        ""
    };
    println!(
        "round,backend,workers,writes,shared,max_attempts,requests,successes,attempts,exhausted,elapsed_ns,successes_per_s,exhausted_rate{diagnostics}"
    );
    type Engine = fn(Case, usize, usize);
    let engines: &[Engine] = if reasons {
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
    let cases: &[_] = if retry {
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
    let rounds = if retry { 10 } else { 4 };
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
            };
            for &position in order {
                let engine = engines[(round + position) % engines.len()];
                engine(case, round, 2_000);
                engine(case, round, REQUESTS);
            }
        }
    }
}
