//! Reduce one checked measurement at a time. Keep no request buffers in
//! the suite index, and never pool latency samples from different seeds.
use crate::{
    input::{Kind, Mode, Workload},
    measure::{Measurement, Reason, Terminal, Worker},
    verify::Run,
};
use anyhow::{Result, ensure};

pub fn operations(workload: Workload) -> &'static [Option<Kind>] {
    use Kind::*;
    match workload {
        Workload::Read8 => &[None, Some(Read8)],
        Workload::PrivateInc | Workload::HotInc => &[None, Some(Increment)],
        Workload::Transfer => &[None, Some(Transfer)],
        Workload::Mixed => &[None, Some(Read8), Some(Transfer)],
        Workload::BitFlip => &[None, Some(BitFlip)],
    }
}

pub fn name(operation: Option<Kind>) -> &'static str {
    match operation {
        None => "all",
        Some(Kind::Read8) => "read8",
        Some(Kind::Increment) => "increment",
        Some(Kind::Transfer) => "transfer",
        Some(Kind::BitFlip) => "bit-flip",
    }
}

pub fn quantile(sorted: &[f64], fraction: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let pos = fraction * (sorted.len() - 1) as f64;
    let low = sorted[pos.floor() as usize];
    Some(low + (sorted[pos.ceil() as usize] - low) * pos.fract())
}

#[derive(Default, PartialEq)]
pub struct Counts {
    pub requests: u64,
    pub attempts: u64,
    pub commits: u64,
    pub conflicts: u64,
    pub retry_limit: u64,
    pub other_errors: u64,
    pub would_block: u64,
    pub unexpected: u64,
    pub nonfinal_conflicts: u64,
    pub last: [u64; 5],
}

impl Counts {
    // Caller has checked lengths, per-request bounds and terminal reasons.
    // The configuration bounds total attempts by i32::MAX.
    fn record(&mut self, worker: &Worker, i: usize) -> Option<usize> {
        self.requests += 1;
        self.attempts += u64::from(worker.attempts[i]);
        self.conflicts += u64::from(worker.conflicts[i]);
        self.nonfinal_conflicts += u64::from(worker.nonfinal_conflicts[i]);
        match &worker.terminal[i] {
            Terminal::Committed => {
                self.commits += 1;
                Some(0)
            }
            Terminal::RetryLimit(reason) => {
                self.retry_limit += 1;
                self.last[match reason {
                    Reason::Begin => 0,
                    Reason::Read => 1,
                    Reason::WriteLock => 2,
                    Reason::ClockReservation => 3,
                    Reason::Validation => 4,
                }] += 1;
                Some(1)
            }
            Terminal::Failed(reason) => {
                self.other_errors += 1;
                if reason == "WouldBlock" {
                    self.would_block += 1;
                    Some(2)
                } else {
                    self.unexpected += 1;
                    None
                }
            }
        }
    }

    fn check(&self, limit: u32, allow_block: bool) -> Result<()> {
        ensure!(
            self.other_errors == self.would_block + self.unexpected
                && self.requests == self.commits + self.retry_limit + self.other_errors
                && self.attempts == self.commits + self.conflicts + self.other_errors
                && self.conflicts == self.nonfinal_conflicts + self.retry_limit
                && self.last.iter().sum::<u64>() == self.retry_limit
                && (self.requests..=self.requests * u64::from(limit)).contains(&self.attempts),
            "operation count identities"
        );
        ensure!(
            self.unexpected == 0 && (allow_block || self.would_block == 0),
            "unexpected terminal failure"
        );
        Ok(())
    }

    fn add(&mut self, other: &Self) {
        self.requests += other.requests;
        self.attempts += other.attempts;
        self.commits += other.commits;
        self.conflicts += other.conflicts;
        self.retry_limit += other.retry_limit;
        self.other_errors += other.other_errors;
        self.would_block += other.would_block;
        self.unexpected += other.unexpected;
        self.nonfinal_conflicts += other.nonfinal_conflicts;
        for (a, b) in self.last.iter_mut().zip(other.last) {
            *a += b;
        }
    }

    pub fn success(&self) -> Option<f64> {
        ratio(self.commits, self.requests)
    }
}

pub fn ratio(n: u64, d: u64) -> Option<f64> {
    (d != 0).then(|| n as f64 / d as f64)
}

#[derive(Default)]
pub struct Latency {
    pub samples: usize,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
    pub max: Option<f64>,
}

impl Latency {
    fn reduce(mut values: Vec<f64>) -> Self {
        values.sort_unstable_by(f64::total_cmp);
        Self {
            samples: values.len(),
            p50: quantile(&values, 0.50),
            p95: quantile(&values, 0.95),
            p99: quantile(&values, 0.99),
            max: values.last().copied(),
        }
    }
}

#[derive(Default)]
pub struct Fairness {
    pub success: Option<f64>,
    pub longest: u64,
}

#[derive(Default)]
pub struct Stats {
    pub counts: Counts,
    pub workers: Vec<Fairness>,
    pub latency: [Latency; 3],
    #[cfg(feature = "diagnostic")]
    pub diagnostic: crate::diagnostic::Counts,
    #[cfg(feature = "diagnostic")]
    pub native: crate::diagnostic::Native,
    #[cfg(feature = "diagnostic")]
    pub final_read_slots: u64,
    #[cfg(feature = "diagnostic")]
    pub final_write_slots: u64,
}

impl Stats {
    #[cfg(feature = "diagnostic")]
    fn native_counts(&mut self, worker: &Worker, filter: Option<Kind>) {
        for (kind, n) in &worker.diagnostic.native_by_operation {
            if filter.is_some_and(|op| op != *kind) {
                continue;
            }
            // Availability is fixed by backend and checked for each worker.
            let sum = |a: Option<u64>, b: Option<u64>| b.map(|v| a.unwrap_or(0) + v);
            self.native.cas_attempts = sum(self.native.cas_attempts, n.cas_attempts);
            self.native.validations = sum(self.native.validations, n.validations);
            self.native.scanned_entries = sum(self.native.scanned_entries, n.scanned_entries);
        }
    }

    pub fn collect(
        workers: &[Worker],
        filter: Option<Kind>,
        limit: u32,
        allow_block: bool,
        latency_mode: bool,
    ) -> Result<Self> {
        let mut stats = Self::default();
        let mut latency: [Vec<f64>; 3] = Default::default();
        for worker in workers {
            let mut local = Counts::default();
            let (mut streak, mut longest) = (0, 0);
            for (i, kind) in worker.operations.iter().enumerate() {
                if filter.is_some_and(|op| op != *kind) {
                    continue;
                }
                let outcome = local.record(worker, i);
                if outcome == Some(1) {
                    streak += 1;
                    longest = longest.max(streak);
                } else {
                    streak = 0;
                }
                if latency_mode && let (Some(samples), Some(reason)) = (&worker.latency, outcome) {
                    latency[reason].push(samples.ns[i] as f64);
                }
                #[cfg(feature = "diagnostic")]
                {
                    let request = worker.diagnostic.requests[i];
                    if let Some(ns) = request.counts.lock_hold_ns {
                        ensure!(
                            stats
                                .diagnostic
                                .lock_hold_ns
                                .unwrap_or(0)
                                .checked_add(ns)
                                .is_some(),
                            "lock duration overflow"
                        );
                    }
                    stats.diagnostic.add(request.counts);
                    stats.final_read_slots += request.final_read_slots;
                    stats.final_write_slots += request.final_write_slots;
                }
            }
            #[cfg(feature = "diagnostic")]
            stats.native_counts(worker, filter);
            local.check(limit, allow_block)?;
            stats.counts.add(&local);
            stats.workers.push(Fairness {
                success: local.success(),
                longest,
            });
        }
        let counts = &stats.counts;
        counts.check(limit, allow_block)?;
        if latency_mode {
            stats.latency = latency.map(Latency::reduce);
            for (reason, expected) in [counts.commits, counts.retry_limit, counts.would_block]
                .into_iter()
                .enumerate()
            {
                ensure!(
                    stats.latency[reason].samples as u64 == expected,
                    "latency outcome count"
                );
            }
        }
        Ok(stats)
    }

    pub fn checked(row: &Run, data: &Measurement, summarize: bool) -> Result<Vec<Self>> {
        // A single-operation workload uses its filtered statistics for
        // both output labels. Filtering still rejects a stray operation
        // through the request total, independently of the input check.
        let scopes = operations(row.workload);
        let single = scopes.len() == 2;
        let stats = scopes[usize::from(single)..]
            .iter()
            .map(|&op| {
                Self::collect(
                    &data.workers,
                    op,
                    row.max_attempts,
                    false,
                    summarize && data.mode == Mode::Latency,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let all = &stats[0].counts;
        let mut sum = Counts::default();
        for op in &stats[usize::from(!single)..] {
            sum.add(&op.counts);
        }
        ensure!(
            sum == *all
                && all.requests == row.requests
                && all.attempts == row.attempts
                && all.commits == row.commits
                && all.conflicts == row.conflicts
                && all.retry_limit == row.retry_limit
                && all.other_errors == row.other_errors.values().sum::<u64>(),
            "operation totals mismatch"
        );
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_condition_is_a_non_conflicting_terminal_attempt() {
        let mut worker = Worker {
            terminal: vec![
                Terminal::Committed,
                Terminal::RetryLimit(Reason::Read),
                Terminal::Failed("WouldBlock".into()),
                Terminal::Failed("Budget".into()),
            ],
            attempts: vec![1, 2, 2, 1],
            conflicts: vec![0, 2, 1, 0],
            nonfinal_conflicts: vec![0, 1, 1, 0],
            ..Worker::default()
        };
        let mut counts = Counts::default();
        assert_eq!(counts.record(&worker, 0), Some(0));
        assert_eq!(counts.record(&worker, 1), Some(1));
        assert_eq!(counts.record(&worker, 2), Some(2));
        counts.check(2, true).unwrap();
        assert!(counts.check(2, false).is_err());
        assert_eq!(
            (counts.requests, counts.attempts, counts.conflicts),
            (3, 5, 3)
        );
        assert_eq!(counts.other_errors, 1);
        assert_eq!(ratio(counts.would_block, counts.requests), Some(1. / 3.));
        assert_eq!(
            ratio(counts.retry_limit + counts.other_errors, counts.requests),
            Some(2. / 3.)
        );
        assert_eq!(counts.record(&worker, 3), None);
        assert_eq!((counts.other_errors, counts.unexpected), (2, 1));
        assert!(counts.check(2, true).is_err());
        worker.conflicts[2] = 2;
        let mut bad = Counts::default();
        bad.record(&worker, 2);
        assert!(bad.check(2, true).is_err());
    }
}
