//! Host-only SPI observations. One AOT request at a time runs on each
//! worker. No shared counter or observer hook is installed in a backend.
use crate::{
    input::{EXTENDED_R, Kind, Operation, R, W, Workload},
    measure::{Terminal, Worker},
    verify::Trial,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{cell::Cell, collections::BTreeMap, marker::PhantomData, time::Instant};
use stm::{Attempt, Backend, ConflictReason, Counters, Fault};
use stm_backends::{GlobalLock, Tl2};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Counts {
    pub begin_failures: u64,
    pub aborts: u64,
    pub commit_failures: u64,
    pub commits: u64,
    pub read_calls: u64,
    pub write_calls: u64,
    pub read_slots: u64,
    pub write_slots: u64,
    pub conflicts: [u64; 5],
    pub lock_hold_ns: Option<u64>,
}

pub const REASONS: [ConflictReason; 5] = [
    ConflictReason::Begin,
    ConflictReason::Read,
    ConflictReason::WriteLock,
    ConflictReason::ClockReservation,
    ConflictReason::Validation,
];

impl Counts {
    pub fn add(&mut self, other: Self) {
        self.begin_failures += other.begin_failures;
        self.aborts += other.aborts;
        self.commit_failures += other.commit_failures;
        self.commits += other.commits;
        self.read_calls += other.read_calls;
        self.write_calls += other.write_calls;
        self.read_slots += other.read_slots;
        self.write_slots += other.write_slots;
        for (total, n) in self.conflicts.iter_mut().zip(other.conflicts) {
            *total += n;
        }
        if let Some(ns) = other.lock_hold_ns {
            self.lock_hold_ns = Some(self.lock_hold_ns.unwrap_or(0).saturating_add(ns));
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub counts: Counts,
    pub final_read_slots: u64,
    pub final_write_slots: u64,
    // The final SPI fault, independent of the generated request Report.
    final_conflict: Option<usize>,
}

impl Request {
    // Remove the terminal attempt. The remaining conflict phases and slot
    // counts must be explainable by the earlier, all-conflicting attempts.
    fn check_final(
        &self,
        terminal: &Terminal,
        reads: u64,
        writes: u64,
        tl2: bool,
        short: bool,
    ) -> Result<()> {
        let mut c = self.counts;
        let r = self.final_read_slots;
        let w = self.final_write_slots;
        let full = r == reads && w == writes;
        match (terminal, self.final_conflict) {
            (Terminal::RetryLimit(reason), Some(index)) if index < REASONS.len() => {
                let kind = REASONS[index];
                ensure!(
                    c.conflicts[index] > 0 && *reason == kind.into(),
                    "diagnostic final reason"
                );
                c.conflicts[index] -= 1;
                match kind {
                    ConflictReason::Begin => {
                        ensure!(
                            c.begin_failures > 0 && r == 0 && w == 0,
                            "diagnostic final begin"
                        );
                        c.begin_failures -= 1;
                    }
                    ConflictReason::Read | ConflictReason::Validation if !full => {
                        ensure!(
                            c.aborts > 0
                                && r < reads
                                && w == 0
                                && (kind == ConflictReason::Read || !tl2),
                            "diagnostic final abort"
                        );
                        c.aborts -= 1;
                    }
                    _ => {
                        ensure!(
                            kind != ConflictReason::Read && c.commit_failures > 0 && full,
                            "diagnostic final commit"
                        );
                        c.commit_failures -= 1;
                    }
                }
            }
            (Terminal::Committed, None) if full || short => (),
            (reason, None) if reason.is_blocked() && c.aborts > 0 && r == 2 && w == 0 => {
                // Both cursor reads succeeded. The DSL condition, not a
                // failed SPI read, ended this attempt before any write.
                c.aborts -= 1;
            }
            _ => anyhow::bail!("diagnostic final conflict"),
        }
        let [begin, read, lock, clock, validation] = c.conflicts;
        let other_reads = reads * c.commit_failures;
        ensure!(
            c.begin_failures == begin
                && c.aborts >= read
                && c.commit_failures >= lock + clock
                && (!tl2 || c.aborts == read)
                && c.aborts + c.commit_failures == read + lock + clock + validation
                && (other_reads..=other_reads + c.aborts * (reads - 1))
                    .contains(&(c.read_slots - r))
                && c.write_slots - w == writes * c.commit_failures,
            "diagnostic retry phases or log usage"
        );
        Ok(())
    }
}

thread_local! {
    static REQUEST: Cell<Request> = Cell::default();
}

fn record_attempt(counts: Counts, fault: Option<Fault>) {
    let mut request = REQUEST.get();
    request.final_conflict = match fault {
        Some(Fault::Conflict(reason)) => REASONS.iter().position(|&v| v == reason),
        _ => None,
    };
    if let Some(index) = request.final_conflict {
        request.counts.conflicts[index] += 1;
    }
    request.final_read_slots = counts.read_slots;
    request.final_write_slots = counts.write_slots;
    request.counts.add(counts);
    REQUEST.set(request);
}

#[derive(Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Native {
    pub cas_attempts: Option<u64>,
    pub validations: Option<u64>,
    pub scanned_entries: Option<u64>,
}

impl Native {
    fn checked(first: Option<Counters>, reset: Option<Counters>) -> Result<Self> {
        let expected = first.map(|c| Counters {
            cas_attempts: c.cas_attempts.map(|_| 0),
            validations: c.validations.map(|_| 0),
            scanned_entries: c.scanned_entries.map(|_| 0),
        });
        ensure!(reset == expected, "backend counters failed to reset");
        let c = first.unwrap_or_default();
        Ok(Self {
            cas_attempts: c.cas_attempts,
            validations: c.validations,
            scanned_entries: c.scanned_entries,
        })
    }

    fn check(&self, backend: &str, sequential: bool, kind: Kind, c: Counts) -> Result<()> {
        let fields = [self.cas_attempts, self.validations, self.scanned_entries];
        if backend == GlobalLock::ID {
            ensure!(fields == [None; 3], "unsupported backend counters");
            return Ok(());
        }
        let [Some(cas), Some(validations), Some(scans)] = fields else {
            anyhow::bail!("missing backend counters");
        };
        let r = if matches!(
            kind,
            Kind::BitFlip | Kind::Enqueue | Kind::Dequeue | Kind::Sum8
        ) {
            EXTENDED_R
        } else {
            R
        } as u64;
        let w = W as u64;
        let (reads, writes) = shape(kind);
        let committed_updates = c.commits * u64::from(writes != 0);
        let updates = committed_updates + c.commit_failures;
        let [_, read, write_lock, clock, validation] = c.conflicts;
        // A complete body visits distinct slots, reading before writing.
        // Aborted bodies can touch a shorter prefix of the reads.
        let lookups = (c.commits + c.commit_failures)
            * (reads * (reads - 1) + writes * writes.saturating_sub(1))
            / 2;
        let mut scan_floor = lookups;
        let mut ring_ceiling = lookups;
        let ring = matches!(kind, Kind::Enqueue | Kind::Dequeue);
        if ring {
            // Completed bodies account for the lookups above. A failed
            // read after k successes costs k*(k+1)/2 additional lookups.
            // WouldBlock costs exactly one lookup over two cursor reads.
            let blocked = c.aborts + c.commit_failures - (read + write_lock + clock + validation);
            let prefix = c.read_slots - reads * updates - 2 * blocked;
            // Only a dequeuer can fail on read 3. Every such attempt
            // contributes one extra lookup beyond its two prior reads.
            let failures = c.aborts - blocked;
            scan_floor += blocked + prefix + prefix.saturating_sub(failures);
            ring_ceiling += blocked + prefix + if kind == Kind::Dequeue { prefix / 2 } else { 0 };
        }
        if backend == Tl2::ID {
            // A busy lock may fail before its CAS. An attempt reaching clock
            // reservation has already executed one CAS per written slot.
            let reservations = committed_updates + clock + validation;
            ensure!(
                ((1 + writes) * reservations..=c.write_calls + reservations).contains(&cas)
                    && validations == committed_updates + validation,
                "invalid TL2 diagnostics"
            );
            // Standard updates own all cells read. Each validated read
            // counts once plus the comparisons in a binary search over
            // one or two owned entries. Failed passes visit at least one.
            if matches!(kind, Kind::Increment | Kind::BitFlip) {
                // The single read is owned. Every validation, including
                // a failed one, visits the read and the only write.
                ensure!(scans == 2 * validations, "invalid scan count");
            }
            if ring {
                // Only one cursor is owned. A failed validation must
                // visit head first, which is owned only by a dequeuer.
                let first = if kind == Kind::Dequeue { 2 } else { 1 };
                scan_floor += (reads + writes) * committed_updates + first * validation;
                // Failure may add one search for a foreign lock on an
                // unowned read, but ends the pass at that read.
                let last = if kind == Kind::Dequeue { 5 } else { 4 };
                ring_ceiling += (reads + writes) * committed_updates + last * validation;
            } else if writes > 0 {
                let per_entry = 1 + writes;
                scan_floor += per_entry * (committed_updates * reads + validation);
            }
        } else {
            // A failed first CAS leads to a revalidation. Only a successful
            // pass can reach CAS #2, which can then lose the update lock.
            // Read conflicts follow a successful read-side revalidation.
            ensure!(
                (updates..=2 * updates).contains(&cas),
                "invalid NOrec CAS count"
            );
            let second = cas - updates;
            let commit_validations = c.commit_failures - write_lock;
            ensure!(
                (kind != Kind::Dequeue || second == 0)
                    && second >= write_lock
                    && second + commit_validations <= updates
                    && (second + read + validation..=c.read_calls + second + commit_validations)
                        .contains(&validations)
                    && (!sequential || validations == 0),
                "invalid NOrec diagnostics"
            );
            if matches!(kind, Kind::Increment | Kind::BitFlip) {
                // Read-side revalidation sees an empty log. Commit-side
                // revalidation visits one entry unless it fails on an odd
                // sequence before scanning. Every second CAS follows a scan.
                ensure!(
                    (second..=second + commit_validations).contains(&scans),
                    "invalid scan count"
                );
            }
            scan_floor += second * reads;
            if ring {
                let commit_passes = second + commit_validations;
                ring_ceiling += commit_passes * reads + (validations - commit_passes) * (reads - 1);
            }
        }
        // Lookups scan at most R + W entries per read and W per write.
        // A validation may also search owned writes for each read entry.
        ensure!(
            scans >= scan_floor
                && (!ring || scans <= ring_ceiling)
                && (!sequential || scans == scan_floor)
                && scans <= (r + w) * c.read_calls + w * c.write_calls + r * (1 + w) * validations,
            "invalid scan count"
        );
        Ok(())
    }
}

// Complete body for fixed paths, upper bound for a search.
fn shape(kind: Kind) -> (u64, u64) {
    match kind {
        Kind::Contains8 => (17, 0),
        Kind::SwapFront => (3, 3),
        Kind::Read8 | Kind::Sum8 => (8, 0),
        Kind::Transfer | Kind::Enqueue => (2, 2),
        Kind::Dequeue => (3, 1),
        Kind::Increment | Kind::BitFlip => (1, 1),
    }
}

#[derive(Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub native_by_operation: BTreeMap<Kind, Native>,
    pub requests: Vec<Request>,
    pub totals: Counts,
}

impl Summary {
    pub fn new(count: usize) -> Self {
        REQUEST.set(Request::default());
        Self {
            requests: vec![Request::default(); count],
            ..Self::default()
        }
    }

    pub fn record(&mut self, i: usize) {
        self.requests[i] = REQUEST.take();
    }

    // Take native counters only after the last worker has finished.
    pub fn finish(
        &mut self,
        kinds: &[Kind],
        counters: impl Iterator<Item = (Kind, (Option<Counters>, Option<Counters>))>,
    ) -> Result<()> {
        for (kind, (first, reset)) in counters {
            let native = Native::checked(first, reset)?;
            if kinds.contains(&kind) {
                self.native_by_operation.insert(kind, native);
            }
        }
        for request in &self.requests {
            self.totals.add(request.counts);
        }
        Ok(())
    }

    pub fn check(&self, trial: &Trial<'_>, worker: &Worker, elapsed: u64) -> Result<()> {
        let global = trial.backend.id == GlobalLock::ID;
        ensure!(
            self.requests.len() == worker.attempts.len(),
            "diagnostic length"
        );
        let mut total = Counts::default();
        let mut by_op = BTreeMap::<Kind, Counts>::new();
        for (i, request) in self.requests.iter().enumerate() {
            let c = request.counts;
            let attempts = u64::from(worker.attempts[i]);
            let ok = u64::from(worker.values[i].is_some());
            let op = trial.input.streams[worker.worker].requests[i];
            let (reads, writes) = match op {
                Operation::Contains8(_, 0) => (17, 0),
                Operation::Contains8(_, 1 | 2) => (4, 0),
                Operation::Contains8(_, key) => (2 * u64::from(key), 0),
                _ => shape(worker.operations[i]),
            };
            // The final search can find key 1 or 2 at the first node.
            // Retries can observe a different order and take the longer path.
            let short = matches!(op, Operation::Contains8(_, 1 | 2))
                && ok == 1
                && request.final_read_slots == 2;
            let completed_reads = if short { 2 } else { reads };

            // Check individual fields before doing arithmetic on saved data.
            ensure!(
                c.commits == ok
                    && c.begin_failures <= attempts
                    && c.aborts <= attempts
                    && c.commit_failures <= attempts
                    && c.begin_failures + c.aborts + c.commit_failures + c.commits == attempts,
                "diagnostic attempts"
            );
            let blocked = u64::from(worker.terminal[i].is_blocked());
            ensure!(c.aborts >= blocked, "diagnostic missing abort");
            let read_aborts = c.aborts - blocked;
            let executed = attempts - c.begin_failures;
            let completed = executed - c.aborts;
            ensure!(
                c.read_calls <= reads * executed
                    && c.read_calls >= completed_reads * completed + read_aborts + 2 * blocked
                    && c.write_calls == writes * completed
                    && c.write_slots == c.write_calls
                    && c.read_slots <= c.read_calls
                    && c.read_calls - c.read_slots == read_aborts,
                "diagnostic calls or log usage"
            );
            ensure!(
                request.final_read_slots <= reads
                    && request.final_write_slots <= writes
                    && request.final_read_slots <= c.read_slots
                    && request.final_write_slots <= c.write_slots
                    && (ok == 0
                        || (request.final_read_slots == completed_reads
                            && request.final_write_slots == writes)),
                "diagnostic final log usage"
            );
            ensure!(
                c.lock_hold_ns.is_some() == global
                    && c.lock_hold_ns
                        .is_none_or(|ns| ns <= elapsed && (executed > 0 || ns == 0)),
                "diagnostic lock interval"
            );
            for (&kind, n) in REASONS.iter().zip(c.conflicts) {
                ensure!(
                    n <= attempts
                        && (n == 0
                            || trial.backend.permits(
                                trial.group.workload,
                                trial.group.workers,
                                op.kind(),
                                kind.into()
                            )),
                    "diagnostic conflict reason"
                );
            }
            ensure!(
                c.conflicts.iter().sum::<u64>() == u64::from(worker.conflicts[i])
                    && c.begin_failures == c.conflicts[0]
                    && read_aborts >= c.conflicts[1]
                    && c.commit_failures >= c.conflicts[2] + c.conflicts[3]
                    && (writes > 0 || c.commit_failures == 0)
                    && (trial.backend.id != Tl2::ID || read_aborts == c.conflicts[1]),
                "diagnostic conflict counts"
            );
            // check_final validates the complete terminal attempt and the
            // remaining aborts separately, with the original retry bound.
            request.check_final(
                &worker.terminal[i],
                reads,
                writes,
                trial.backend.id == Tl2::ID,
                short,
            )?;
            total.add(c);
            by_op.entry(worker.operations[i]).or_default().add(c);
        }
        ensure!(
            total == self.totals && total.lock_hold_ns.is_none_or(|ns| ns <= elapsed),
            "diagnostic totals"
        );
        ensure!(
            self.native_by_operation.keys().eq(by_op.keys()),
            "diagnostic operation mismatch"
        );
        for (kind, counts) in by_op {
            let sequential = trial.group.workers == 1
                || matches!(trial.group.workload, Workload::Read8 | Workload::ArraySum8);
            // Search lengths and swap conflicts depend on the results of
            // other workers. Check their native counters in verify::list8.
            if trial.group.workload != Workload::List8 || global {
                self.native_by_operation[&kind].check(
                    trial.backend.id,
                    sequential,
                    kind,
                    counts,
                )?;
            }
        }
        Ok(())
    }
}

// Scratch-local slot sets distinguish a repeated read from a read of a
// buffered value, which never consumes a shared-read log entry.
pub struct Measured<B>(PhantomData<B>);
pub struct Scratch<S, const R: usize, const W: usize> {
    inner: S,
    reads: [usize; R],
    writes: [usize; W],
}

pub struct Tx<'a, T> {
    inner: T,
    reads: &'a mut [usize],
    writes: &'a mut [usize],
    counts: Counts,
    acquired: Option<Instant>,
    fault: Option<Fault>,
}

impl<B: Backend> Backend for Measured<B> {
    const ID: &'static str = B::ID;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<B::Scratch<R, W>, R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, B::Tx<'a, N, R, W>>;

    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        B::init(initial)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        B::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        Scratch {
            inner: B::scratch(),
            reads: [0; R],
            writes: [0; W],
        }
    }
    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        B::take_counters(&mut scratch.inner)
    }
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        let global = B::ID == GlobalLock::ID;
        match B::begin(store, &mut scratch.inner) {
            Ok(inner) => Ok(Tx {
                inner,
                acquired: global.then(Instant::now),
                reads: &mut scratch.reads,
                writes: &mut scratch.writes,
                counts: Counts::default(),
                fault: None,
            }),
            Err(fault) => {
                record_attempt(
                    Counts {
                        begin_failures: 1,
                        lock_hold_ns: global.then_some(0),
                        ..Counts::default()
                    },
                    Some(fault),
                );
                Err(fault)
            }
        }
    }
}

fn interval(start: Option<Instant>) -> Option<u64> {
    start.map(|t| u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX))
}

impl<T: Attempt> Attempt for Tx<'_, T> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.counts.read_calls += 1;
        let result = self.inner.read(slot);
        let read = self.counts.read_slots as usize;
        if let Err(fault) = result {
            self.fault = Some(fault);
        } else if !self.writes[..self.counts.write_slots as usize].contains(&slot)
            && !self.reads[..read].contains(&slot)
        {
            self.reads[read] = slot;
            self.counts.read_slots += 1;
        }
        result
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.counts.write_calls += 1;
        let result = self.inner.write(slot, value);
        let written = self.counts.write_slots as usize;
        if let Err(fault) = result {
            self.fault = Some(fault);
        } else if !self.writes[..written].contains(&slot) {
            self.writes[written] = slot;
            self.counts.write_slots += 1;
        }
        result
    }

    fn commit(mut self) -> Result<(), Fault> {
        let result = self.inner.commit();
        self.counts.lock_hold_ns = interval(self.acquired);
        self.counts.commits = u64::from(result.is_ok());
        self.counts.commit_failures = u64::from(result.is_err());
        record_attempt(self.counts, result.err());
        result
    }

    fn abort(mut self) {
        self.inner.abort();
        self.counts.lock_hold_ns = interval(self.acquired);
        self.counts.aborts = 1;
        record_attempt(self.counts, self.fault);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stm_backends::{NorecWithCounters, Tl2WithCounters};
    use stm_workloads::bank;

    #[test]
    fn revalidation_covers_mixed_readers_and_second_writer_cas() {
        let mut native = Native {
            cas_attempts: Some(0),
            validations: Some(1),
            scanned_entries: Some(28),
        };
        let mut counts = Counts {
            commits: 1,
            read_calls: 8,
            ..Default::default()
        };
        let norec = stm_backends::Norec::ID;
        native.check(norec, false, Kind::Read8, counts).unwrap();
        assert!(native.check(norec, true, Kind::Read8, counts).is_err());
        counts.aborts = 1;
        counts.conflicts[1] = 1;
        counts.read_calls += 1;
        native.check(norec, false, Kind::Read8, counts).unwrap();
        native.validations = Some(0);
        assert!(native.check(norec, false, Kind::Read8, counts).is_err());

        let mut writer = Counts {
            commit_failures: 1,
            read_calls: 1,
            write_calls: 1,
            ..Default::default()
        };
        writer.conflicts[2] = 1;
        native = Native {
            cas_attempts: Some(2),
            validations: Some(1),
            scanned_entries: Some(1),
        };
        native.check(norec, false, Kind::Increment, writer).unwrap();
        native.validations = Some(0);
        assert!(native.check(norec, false, Kind::Increment, writer).is_err());
        native.validations = Some(1);
        native.cas_attempts = Some(1);
        assert!(native.check(norec, false, Kind::Increment, writer).is_err());
    }

    #[test]
    fn ring_abort_visits_only_the_two_cursor_reads_without_native_cas() {
        use stm_workloads::ring;
        fn check<B: Backend>(backend: &str, kind: Kind) {
            let mut summary = Summary::new(1);
            let initial_tail = if kind == Kind::Enqueue { 255 } else { 0 };
            let db = ring::Stm::<Measured<B>>::with_layout(ring::Ring {
                queue: [0; 256],
                head: [0],
                tail: [initial_tail],
            })
            .unwrap();
            let mut cx = ring::Context::<_, EXTENDED_R, W>::new();
            let q = db.queue().array();
            let head = db.head().at(0).unwrap();
            let tail = db.tail().at(0).unwrap();
            let policy = stm::Policy::max_attempts(8).unwrap();
            let report = if kind == Kind::Enqueue {
                ring::enqueue::bind(&db, q, head, tail, 9)
                    .unwrap()
                    .run(&mut cx, policy)
            } else {
                ring::dequeue::bind(&db, q, head, tail)
                    .unwrap()
                    .run(&mut cx, policy)
            };
            assert_eq!(report.result, Err(stm::Error::WouldBlock));
            let values = db.into_values();
            assert_eq!(values.queue, [0; 256]);
            assert_eq!(values.head, [0]);
            assert_eq!(values.tail, [initial_tail]);
            summary.record(0);
            summary
                .finish(
                    &[kind],
                    std::iter::once((kind, (cx.take_counters(), cx.take_counters()))),
                )
                .unwrap();
            let counts = summary.totals;
            assert_eq!(
                (counts.aborts, counts.read_slots, counts.write_slots),
                (1, 2, 0)
            );
            let mut native = summary.native_by_operation.remove(&kind).unwrap();
            assert_eq!(
                (
                    native.cas_attempts,
                    native.validations,
                    native.scanned_entries
                ),
                (Some(0), Some(0), Some(1))
            );
            native.check(backend, false, kind, counts).unwrap();
            for bad in [0, 2] {
                native.scanned_entries = Some(bad);
                assert!(native.check(backend, false, kind, counts).is_err());
            }
        }
        for kind in [Kind::Enqueue, Kind::Dequeue] {
            check::<Tl2WithCounters>(Tl2::ID, kind);
            check::<NorecWithCounters>(stm_backends::Norec::ID, kind);
        }
    }

    #[test]
    fn abort_prefix_and_remaining_conflicts_must_fit_their_phases() {
        let reason = Terminal::RetryLimit(ConflictReason::Validation.into());
        let mut request = Request {
            counts: Counts {
                aborts: 2,
                read_slots: 8,
                conflicts: [0, 1, 0, 0, 1],
                ..Default::default()
            },
            final_read_slots: 1,
            final_write_slots: 0,
            final_conflict: Some(4),
        };
        request.check_final(&reason, 8, 0, false, false).unwrap();
        request.final_read_slots = 0;
        assert!(request.check_final(&reason, 8, 0, false, false).is_err());
        request.final_read_slots = 1;
        assert!(request.check_final(&reason, 8, 0, true, false).is_err());

        // A failed read and a validation failure could occur in the
        // opposite order, but a read conflict cannot end a commit.
        request.counts = Counts {
            aborts: 1,
            commit_failures: 1,
            read_slots: 3,
            write_slots: 2,
            conflicts: [0, 1, 0, 0, 1],
            ..Default::default()
        };
        assert!(request.check_final(&reason, 2, 2, false, false).is_err());
        request.final_read_slots = 2;
        request.final_write_slots = 2;
        request.check_final(&reason, 2, 2, false, false).unwrap();
    }

    #[test]
    fn failed_begin_abort_and_commit_are_distinct_and_reuse_scratch() {
        type D = Measured<GlobalLock>;
        let mut summary = Summary::new(2);
        let store = D::init([10, 20]);
        let mut other = GlobalLock::scratch::<1, 1>();
        let mut cx = D::scratch::<1, 1>();
        let held = GlobalLock::begin(&store, &mut other).unwrap();
        assert!(matches!(
            D::begin(&store, &mut cx),
            Err(Fault::Conflict(ConflictReason::Begin))
        ));
        held.abort();
        let mut tx = D::begin(&store, &mut cx).unwrap();
        tx.write(0, 11).unwrap();
        tx.write(0, 12).unwrap();
        assert_eq!(tx.read(0), Ok(12));
        assert_eq!(tx.read(1), Ok(20));
        assert_eq!(tx.read(1), Ok(20));
        assert_eq!(tx.write(1, 3), Err(Fault::WriteFull));
        tx.abort();
        summary.record(0);
        let mut tx = D::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read(0), Ok(10));
        tx.write(0, 13).unwrap();
        tx.commit().unwrap();
        summary.record(1);
        summary
            .finish(
                &[Kind::Read8],
                std::iter::once((
                    Kind::Read8,
                    (D::take_counters(&mut cx), D::take_counters(&mut cx)),
                )),
            )
            .unwrap();
        assert_eq!(D::into_values(store), [13, 20]);
        assert_eq!(summary.requests[0].counts.conflicts, [1, 0, 0, 0, 0]);
        assert_eq!(summary.requests[0].final_conflict, None);
        assert_eq!(summary.requests[1].counts.conflicts, [0; 5]);
        let counts = summary.totals;
        assert_eq!(
            (counts.begin_failures, counts.aborts, counts.commits),
            (1, 1, 1)
        );
        assert_eq!((counts.read_calls, counts.write_calls), (4, 4));
        assert_eq!((counts.read_slots, counts.write_slots), (2, 2));
        assert!(counts.lock_hold_ns.is_some());
        assert_eq!(summary.native_by_operation[&Kind::Read8].cas_attempts, None);
    }

    #[test]
    fn stale_commit_is_counted_and_native_counters_are_reset() {
        type D = Measured<Tl2WithCounters>;
        let mut summary = Summary::new(1);
        let store = D::init([0]);
        let mut cx = D::scratch::<1, 1>();
        let mut other = Tl2WithCounters::scratch::<1, 1>();
        let mut tx = D::begin(&store, &mut cx).unwrap();
        assert_eq!(tx.read(0), Ok(0));
        tx.write(0, 2).unwrap();
        let mut writer = Tl2WithCounters::begin(&store, &mut other).unwrap();
        writer.write(0, 1).unwrap();
        writer.commit().unwrap();
        assert_eq!(
            tx.commit(),
            Err(Fault::Conflict(ConflictReason::Validation))
        );
        summary.record(0);
        summary
            .finish(
                &[Kind::Read8],
                std::iter::once((
                    Kind::Read8,
                    (D::take_counters(&mut cx), D::take_counters(&mut cx)),
                )),
            )
            .unwrap();
        assert_eq!(summary.totals.commit_failures, 1);
        assert_eq!(summary.totals.conflicts, [0, 0, 0, 0, 1]);
        assert_eq!(summary.requests[0].final_conflict, Some(4));
        assert_eq!(
            summary.native_by_operation[&Kind::Read8].cas_attempts,
            Some(2)
        );
        assert_eq!(
            summary.native_by_operation[&Kind::Read8].validations,
            Some(1)
        );
        assert_eq!(summary.totals.lock_hold_ns, None);
        D::begin(&store, &mut cx).unwrap().commit().unwrap();
        assert_eq!(D::into_values(store), [1]);

        let db =
            bank::Stm::<Measured<NorecWithCounters>>::with_layout(bank::Layout::fixed::<u32, 1>([
                0,
            ]))
            .unwrap();
        let mut cx = bank::Context::<_, 1, 1>::new();
        let call = bank::increment::bind(&db, db.values().at(0).unwrap()).unwrap();
        assert_eq!(
            call.run(&mut cx, stm::Policy::max_attempts(1).unwrap())
                .result,
            Ok(1)
        );
        let first = cx.take_counters();
        assert_eq!(first.unwrap().cas_attempts, Some(1));
        assert!(Native::checked(first, first).is_err());
        let zero = cx.take_counters();
        assert_eq!(zero.unwrap().cas_attempts, Some(0));
        assert_eq!(zero.unwrap().validations, Some(0));
        assert_eq!(zero.unwrap().scanned_entries, Some(0));
    }
}
