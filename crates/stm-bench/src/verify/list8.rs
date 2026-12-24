//! Check the two possible lists and necessary bounds on peer updates.
//! Prefix opacity is checked separately in stm-conformance.
use crate::input::backend;
use crate::{
    input::{Input, Kind},
    measure::{Measurement, Reason},
};
use anyhow::{Result, ensure};
use stm::Backend;
use stm_backends::GlobalLock;

pub(super) fn check(input: &Input, data: &Measurement, cells: &mut [u32]) -> Result<()> {
    let swaps = |worker: &crate::measure::Worker| {
        worker
            .operations
            .iter()
            .zip(&worker.values)
            .filter(|(op, value)| **op == Kind::SwapFront && value.is_some())
            .count() as u64
    };
    let total: u64 = data.workers.iter().map(swaps).sum();
    if total % 2 == 1 {
        cells[0] = 2;
        cells[2] = 3;
        cells[4] = 1;
    }
    // Without any successful update, no optimistic writer could
    // encounter a locked or stale slot on the first attempt.
    let commits: u64 = data.workers.iter().map(|w| w.commits).sum();
    ensure!(data.backend == GlobalLock::ID || total > 0, "no list8 swap");
    for (stream, worker) in input.streams.iter().zip(&data.workers) {
        let peers = total - swaps(worker);
        #[cfg(feature = "diagnostic")]
        diagnostics::check(stream, worker, &data.backend, peers)?;
        #[cfg(not(feature = "diagnostic"))]
        let _ = stream;
        let last = |reason| worker.last_conflicts.get(&reason).copied().unwrap_or(0);
        if data.backend == backend::NOREC {
            // An odd sequence may block many starts. Each subsequent
            // successful start must have seen the completed publication.
            ensure!(
                (peers != 0 || worker.conflicts.iter().all(|&c| c == 0))
                    && last(Reason::Validation)
                        + 2 * last(Reason::Read)
                        + 3 * last(Reason::WriteLock)
                        <= peers,
                "NOrec list8 conflicts exceed peer swaps"
            );
        } else if data.backend == backend::TL2 {
            // Validation only fails on a committed change to the root.
            ensure!(
                last(Reason::Validation) <= peers,
                "TL2 list8 validation exceeds peer swaps"
            );
        } else {
            ensure!(
                commits > worker.commits || worker.conflicts.iter().all(|&c| c == 0),
                "list8 begin conflict without a peer commit"
            );
        }
    }
    #[cfg(feature = "diagnostic")]
    ensure!(
        total == 0
            || input
                .streams
                .iter()
                .zip(&data.workers)
                .any(|(stream, worker)| diagnostics::can_swap_first(stream, worker)),
        "list8 no possible first swap"
    );
    Ok(())
}

#[cfg(feature = "diagnostic")]
mod diagnostics {
    use super::*;
    use crate::{
        diagnostic::{Counts, Request},
        input::{Operation, Stream},
        measure::{Terminal, Worker},
    };

    #[derive(Default)]
    struct Bounds {
        counts: Counts,
        min_scans: u64,
        max_scans: u64,
        // Final Read failures have known revalidation lengths. For
        // earlier aborts we only know the sum of their prefixes.
        final_restores: u64,
        prior_restores: u64,
        min_abort_scans: u64,
        max_abort_scans: u64,
    }

    fn triangle(n: u64) -> u64 {
        n * (n + 1) / 2
    }

    // A read failure after k successes costs k(k+1)/2 lookups. For
    // earlier attempts only the number and sum of prefixes are known.
    // Convexity gives the extrema by balancing or packing the prefixes.
    fn prefix_bounds(count: u64, sum: u64, max: u64, even: bool) -> Result<(u64, u64)> {
        let step = if even { 2 } else { 1 };
        ensure!(
            sum <= max * count && sum.is_multiple_of(step),
            "list8 abort prefix"
        );
        if count == 0 {
            return Ok((0, 0));
        }
        let low = sum / step / count * step;
        let high_count = (sum - low * count) / step;
        let floor = (count - high_count) * triangle(low) + high_count * triangle(low + step);
        let ceiling = (sum / max) * triangle(max) + triangle(sum % max);
        Ok((floor, ceiling))
    }

    impl Bounds {
        // Common checks have bounded all request fields and distinguished
        // failed reads from failed commits and failed starts.
        fn record(
            &mut self,
            op: Operation,
            request: Request,
            terminal: &Terminal,
            tl2: bool,
        ) -> Result<()> {
            let c = request.counts;
            self.counts.add(c);
            let r = request.final_read_slots;
            let search = matches!(op, Operation::Contains8(..));
            let max_prefix = match op {
                Operation::Contains8(_, 1 | 2) if tl2 => 2,
                Operation::Contains8(..) if tl2 => 4,
                Operation::Contains8(_, 0) => 16,
                Operation::Contains8(_, 1 | 2) => 3,
                Operation::Contains8(_, key) => 2 * u64::from(key) - 1,
                _ => 2,
            };
            let mut aborts = c.aborts;
            let completed = if search {
                r * c.commits
            } else {
                3 * (c.commits + c.commit_failures)
            };
            let mut prefix = c.read_slots - completed;
            let mut fixed = if search {
                triangle(completed.saturating_sub(1))
            } else {
                2 * completed
            };
            let mut reads = c.conflicts[1];
            if let Terminal::RetryLimit(reason) = terminal
                && (*reason == Reason::Read
                    || (*reason == Reason::Validation && !tl2 && (search || r < 3)))
            {
                ensure!(
                    r <= max_prefix && (!tl2 || !search || r.is_multiple_of(2)),
                    "list8 final abort prefix"
                );
                aborts -= 1;
                prefix -= r;
                fixed += triangle(r);
                if *reason == Reason::Read {
                    reads -= 1;
                    if !tl2 {
                        // A Read conflict follows successful revalidation
                        // of the whole prefix and a failed candidate reread.
                        fixed += r;
                        self.final_restores += u64::from(r != 0);
                    }
                } else {
                    self.max_abort_scans += r;
                }
            }
            let (lo, hi) = prefix_bounds(aborts, prefix, max_prefix, tl2 && search)?;
            self.min_scans += fixed + lo;
            self.max_scans += fixed + hi;
            // Failed validations may consume the longest prefixes.
            // Remaining entries necessarily passed revalidation.
            let required = prefix.saturating_sub((aborts - reads) * max_prefix);
            self.min_abort_scans += required;
            self.max_abort_scans += prefix;
            self.prior_restores += required.div_ceil(max_prefix);
            Ok(())
        }

        fn native(&self, worker: &Worker, kind: Kind, tl2: bool) -> Result<u64> {
            let n = &worker.diagnostic.native_by_operation[&kind];
            let (Some(cas), Some(validations), Some(scans)) =
                (n.cas_attempts, n.validations, n.scanned_entries)
            else {
                anyhow::bail!("missing list8 backend counters")
            };
            let c = self.counts;
            let [_, read, lock, _, validation] = c.conflicts;
            let updates = if kind == Kind::SwapFront {
                c.commits + c.commit_failures
            } else {
                0
            };
            let (lo, hi, peers) = if tl2 {
                // After acquiring the root, no rival can acquire a link.
                // A stale writer may find a link still locked during
                // release, but fails before the CAS on that link.
                let passes = updates - lock;
                ensure!(
                    validations == passes && (4 * passes..=4 * passes + 2 * lock).contains(&cas),
                    "invalid list8 TL2 counters"
                );
                // Each read visits its log entry and three owned-write
                // comparisons. Stale swaps always fail on the root.
                let scans = 12 * (passes - validation) + 4 * validation;
                (scans, scans, validation)
            } else {
                ensure!(
                    (updates..=2 * updates).contains(&cas),
                    "invalid list8 NOrec CAS"
                );
                let second = cas - updates;
                let commit_passes = second + c.commit_failures - lock;
                ensure!(
                    second >= lock
                        && commit_passes <= updates
                        && (second + validation + read..=c.read_calls + commit_passes)
                            .contains(&validations),
                    "invalid list8 NOrec counters"
                );
                let third_swap = if kind == Kind::Contains8
                    && validations == 1
                    && validation == 1
                    && self.min_scans == self.max_scans
                {
                    // The only revalidation failed. It can see an odd
                    // sequence, diverge at the root or either mutable
                    // link, or finish the prefix before the sequence changes.
                    let prefix = self.max_abort_scans;
                    let length = scans.checked_sub(self.min_scans);
                    ensure!(
                        length.is_some_and(
                            |n| n == prefix || (n < prefix && matches!(n, 0 | 1 | 3 | 5))
                        ),
                        "invalid list8 scan count for failed search validation"
                    );
                    // For p -> q, swap #2 restores root, q.link, then
                    // p.link. Once p.link matches at entry 3, it takes
                    // swap #3 to see q.link differ at entry 5. A complete
                    // five-entry pass could instead fail on the sequence.
                    u64::from(prefix > 5 && length == Some(5))
                } else {
                    0
                };
                let max_log = if kind == Kind::Contains8 { 16 } else { 2 };
                let successful_reads = validations - second - validation - read;
                let ceiling = successful_reads * max_log + commit_passes * 3 + self.max_abort_scans;
                // A failed validation may stop before scanning (odd)
                // or at the root after one swap. Every deeper scan and
                // every nonempty successful pass need a second swap.
                // Final Read passes are in the fixed scan count above.
                // Each second CAS has exactly one full three-slot pass.
                let extra = scans.saturating_sub(self.max_scans + 3 * second + validation);
                let restores =
                    self.final_restores + self.prior_restores.max(extra.div_ceil(max_log));
                // A lost second CAS and a failed candidate reread each
                // need another change after successful revalidation.
                let peers = validations + second + lock + read + restores + third_swap;
                (3 * second + self.min_abort_scans, ceiling, peers)
            };
            ensure!(
                (self.min_scans + lo..=self.max_scans + hi).contains(&scans),
                "invalid list8 scan count"
            );
            Ok(peers)
        }
    }

    #[test]
    fn abort_prefixes_and_retries_use_the_path_of_each_attempt() {
        assert_eq!(prefix_bounds(2, 4, 4, true).unwrap(), (6, 10));
        assert!(prefix_bounds(2, 3, 4, true).is_err());
        assert!(prefix_bounds(2, 6, 2, true).is_err());
        let mut request = Request::default();
        request.counts = Counts {
            commits: 1,
            read_slots: 5,
            read_calls: 6,
            aborts: 1,
            conflicts: [0, 0, 0, 0, 1],
            ..Default::default()
        };
        request.final_read_slots = 2;
        let mut bounds = Bounds::default();
        // Key 2 was second on the interrupted attempt and first on retry.
        bounds
            .record(
                Operation::Contains8(0, 2),
                request,
                &Terminal::Committed,
                false,
            )
            .unwrap();
        assert_eq!((bounds.min_scans, bounds.max_scans), (7, 7));
        assert!(
            bounds
                .record(
                    Operation::Contains8(0, 2),
                    request,
                    &Terminal::Committed,
                    true
                )
                .is_err()
        );
    }

    #[test]
    fn norec_second_cas_and_candidate_reread_need_distinct_peer_updates() {
        use crate::diagnostic::Native;
        let mut worker = Worker::default();
        let mut bounds = Bounds {
            counts: Counts {
                commit_failures: 1,
                read_calls: 3,
                conflicts: [0, 0, 1, 0, 0],
                ..Default::default()
            },
            min_scans: 6,
            max_scans: 6,
            ..Default::default()
        };
        let mut native = Native {
            cas_attempts: Some(2),
            validations: Some(1),
            scanned_entries: Some(9),
        };
        worker
            .diagnostic
            .native_by_operation
            .insert(Kind::SwapFront, native);
        assert_eq!(bounds.native(&worker, Kind::SwapFront, false).unwrap(), 3);
        worker
            .diagnostic
            .native_by_operation
            .get_mut(&Kind::SwapFront)
            .unwrap()
            .scanned_entries = Some(8);
        assert!(bounds.native(&worker, Kind::SwapFront, false).is_err());
        bounds.counts = Counts {
            aborts: 1,
            read_calls: 1,
            conflicts: [0, 1, 0, 0, 0],
            ..Default::default()
        };
        bounds.min_scans = 0;
        bounds.max_scans = 0;
        native = Native {
            cas_attempts: Some(0),
            validations: Some(1),
            scanned_entries: Some(0),
        };
        worker
            .diagnostic
            .native_by_operation
            .insert(Kind::Contains8, native);
        assert_eq!(bounds.native(&worker, Kind::Contains8, false).unwrap(), 2);
    }

    #[cfg(test)]
    fn native_counts(kind: Kind, cas: u64, validations: u64, scans: u64) -> Worker {
        let mut worker = Worker::default();
        worker.diagnostic.native_by_operation.insert(
            kind,
            crate::diagnostic::Native {
                cas_attempts: Some(cas),
                validations: Some(validations),
                scanned_entries: Some(scans),
            },
        );
        worker
    }

    #[test]
    fn tl2_cannot_lose_the_cas_on_the_last_link() {
        let bounds = Bounds {
            counts: Counts {
                commit_failures: 1,
                conflicts: [0, 0, 1, 0, 0],
                ..Default::default()
            },
            min_scans: 6,
            max_scans: 6,
            ..Default::default()
        };
        for cas in 0..=3 {
            let worker = native_counts(Kind::SwapFront, cas, 0, 6);
            assert_eq!(
                bounds.native(&worker, Kind::SwapFront, true).is_ok(),
                cas < 3
            );
        }
    }

    #[test]
    fn norec_one_peer_swap_only_allows_empty_successful_revalidation() {
        let bounds = Bounds {
            counts: Counts {
                commits: 9,
                read_calls: 89,
                ..Default::default()
            },
            min_scans: 508,
            max_scans: 508,
            ..Default::default()
        };
        for extra in 0..=16 {
            let worker = native_counts(Kind::Contains8, 0, 1, 508 + extra);
            let peers = bounds.native(&worker, Kind::Contains8, false).unwrap();
            assert_eq!(peers, if extra == 0 { 1 } else { 2 });
        }
    }

    #[test]
    fn norec_failed_read_revalidates_every_prior_entry() {
        for reason in [Reason::Read, Reason::Validation] {
            let mut request = Request::default();
            request.counts.aborts = 1;
            request.counts.read_calls = 4;
            request.counts.read_slots = 3;
            request.counts.conflicts[reason as usize] = 1;
            request.final_read_slots = 3;
            let mut bounds = Bounds::default();
            bounds
                .record(
                    Operation::Contains8(0, 8),
                    request,
                    &Terminal::RetryLimit(reason),
                    false,
                )
                .unwrap();
            for extra in 0..=4 {
                let worker = native_counts(Kind::Contains8, 0, 1, 6 + extra);
                let required = bounds.native(&worker, Kind::Contains8, false);
                match (reason, extra) {
                    (Reason::Read, 3) => assert_eq!(required.unwrap(), 3),
                    (Reason::Validation, 0 | 1) => assert_eq!(required.unwrap(), 1),
                    (Reason::Validation, 3) => assert_eq!(required.unwrap(), 2),
                    _ => assert!(required.is_err()),
                }
            }
        }
    }

    #[test]
    fn lone_failed_search_validation_can_only_diverge_at_mutable_entries() {
        let mut bounds = Bounds {
            counts: Counts {
                aborts: 1,
                read_calls: 12,
                conflicts: [0, 0, 0, 0, 1],
                ..Default::default()
            },
            min_scans: 962,
            max_scans: 962,
            max_abort_scans: 11,
            ..Default::default()
        };
        for extra in 0..=12 {
            let worker = native_counts(Kind::Contains8, 0, 1, 962 + extra);
            assert_eq!(
                bounds.native(&worker, Kind::Contains8, false).is_ok(),
                matches!(extra, 0 | 1 | 3 | 5 | 11)
            );
        }
        let worker = native_counts(Kind::Contains8, 0, 1, 967);
        for (prefix, peers) in [(5, 2), (6, 3), (11, 3)] {
            bounds.max_abort_scans = prefix;
            assert_eq!(
                bounds.native(&worker, Kind::Contains8, false).unwrap(),
                peers
            );
        }
        // A sequence change after the complete two-entry prefix is legal.
        let worker = native_counts(Kind::Contains8, 0, 1, 964);
        bounds.max_abort_scans = 2;
        bounds.native(&worker, Kind::Contains8, false).unwrap();
        // Two independent root mismatches can also scan two entries.
        bounds.counts.aborts = 2;
        bounds.counts.conflicts[4] = 2;
        bounds.max_abort_scans = 11;
        let worker = native_counts(Kind::Contains8, 0, 2, 964);
        bounds.native(&worker, Kind::Contains8, false).unwrap();
    }

    #[test]
    fn reversed_observation_before_every_first_swap_cannot_be_explained() {
        let mut workers = [Worker::default(), Worker::default()];
        let stream = Stream {
            worker: 0,
            requests: vec![Operation::Contains8(0, 1), Operation::SwapFront(0)],
        };
        for w in &mut workers {
            w.values = vec![Some(1); 2];
            w.terminal = vec![Terminal::Committed, Terminal::Committed];
            w.diagnostic.requests = vec![Request::default(); 2];
            for (request, reads) in w.diagnostic.requests.iter_mut().zip([4, 3]) {
                request.counts.read_slots = reads;
                request.counts.commits = 1;
                request.final_read_slots = reads;
            }
            // Each worker by itself could have been second.
            check(&stream, w, GlobalLock::ID, 1).unwrap();
        }
        assert!(!workers.iter().any(|w| can_swap_first(&stream, w)));
        workers[0].diagnostic.requests[0].final_read_slots = 2;
        assert!(workers.iter().any(|w| can_swap_first(&stream, w)));
        workers[0].values[1] = None;
        assert!(!workers.iter().any(|w| can_swap_first(&stream, w)));
    }

    // The worker that first swaps the front cannot have already
    // observed the reversed order before its first successful swap.
    pub(super) fn can_swap_first(stream: &Stream, worker: &Worker) -> bool {
        for (i, &op) in stream.requests.iter().enumerate() {
            if worker.values[i].is_none() {
                continue;
            }
            match op {
                Operation::SwapFront(_) => return true,
                Operation::Contains8(_, key @ (1 | 2))
                    if worker.diagnostic.requests[i].final_read_slots != 2 * u64::from(key) =>
                {
                    return false;
                }
                _ => (),
            }
        }
        false
    }

    pub(super) fn check(stream: &Stream, worker: &Worker, backend: &str, peers: u64) -> Result<()> {
        let mut search = Bounds::default();
        let mut swap = Bounds::default();
        let tl2 = backend == backend::TL2;
        let mut reversed = false;
        let mut changes = 0u64;
        for (i, &op) in stream.requests.iter().enumerate() {
            let request = worker.diagnostic.requests[i];
            if worker.values[i].is_some() {
                match op {
                    Operation::SwapFront(_) => reversed = !reversed,
                    Operation::Contains8(_, key @ (1 | 2)) => {
                        // An observation opposite to the last known order
                        // requires at least one intervening peer swap.
                        let observed = (request.final_read_slots == 2) == (key == 2);
                        changes += u64::from(observed != reversed);
                        reversed = observed;
                    }
                    _ => (),
                }
            }
            let bounds = if op.kind() == Kind::Contains8 {
                &mut search
            } else {
                &mut swap
            };
            bounds.record(op, request, &worker.terminal[i], tl2)?;
        }
        ensure!(changes <= peers, "list8 search order exceeds peer swaps");
        if backend != GlobalLock::ID {
            let required = search.native(worker, Kind::Contains8, tl2)?
                + swap.native(worker, Kind::SwapFront, tl2)?;
            ensure!(required <= peers, "list8 diagnostics exceed peer swaps");
        }
        Ok(())
    }
}
