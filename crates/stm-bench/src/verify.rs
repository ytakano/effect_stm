//! Recompute the expected state and all run counts from the saved observations.
mod list8;
mod ring;
use crate::{
    bounded_message,
    details::{Archive, Compression},
    input::{Group, Input, Mode, Operation, Workload},
    measure::{Measurement, Registration, Terminal, Worker},
    metadata::Manifest,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use stm::Backend;
use stm_backends::GlobalLock;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Run {
    schema_version: u32,
    pub run_id: String,
    environment_id: String,
    pub backend: String,
    pub measured_id: String,
    pub version_bits: u32,
    pub backend_version_bits: Option<u32>,
    #[serde(default = "crate::writer::missing")]
    pub writer_id_bits: Option<u32>,
    backend_config: String,
    pub mode: Mode,
    execution: String,
    generator_id: String,
    build_id: String,
    program_hash: String,
    budget_mode: String,
    instruction_budget: u32,
    pub workload: Workload,
    pub input_hash: String,
    pub seed: u64,
    run_order: usize,
    pub workers: usize,
    read_cap: usize,
    write_cap: usize,
    pub max_attempts: u32,
    pub elapsed_ns: u64,
    pub requests: u64,
    pub attempts: u64,
    pub commits: u64,
    pub conflicts: u64,
    pub retry_limit: u64,
    pub other_errors: BTreeMap<String, u64>,
    invariant_ok: bool,
    status: String,
    pub read_commits: u64,
    pub min_worker_commits: u64,
    pub max_retry_streak: u64,
    details_sha256: String,
    pub details_compression: Compression,
}

pub struct Trial<'a> {
    pub manifest: &'a Manifest,
    pub group: Group,
    pub limit: u32,
    pub order: usize,
    pub backend: Registration,
    pub input: &'a Input,
    pub input_hash: &'a str,
}

impl Trial<'_> {
    pub fn id(&self) -> String {
        self.group.id(
            self.limit,
            self.backend.id,
            self.manifest.config.version_bits,
        )
    }

    pub fn check(&self, data: &Measurement) -> Result<()> {
        ensure!(
            data.backend == self.backend.id
                && data.measured_id == self.backend.measured_id
                && data.version_bits == self.manifest.config.version_bits
                && data.backend_version_bits == self.backend.backend_version_bits
                && data.writer_id_bits == self.backend.writer_id_bits,
            bounded_message(format_args!(
                "measured backend mismatch: expected {}, got {:?}",
                self.backend.id, data.backend
            ))
        );
        ensure!(
            data.run_id == self.id(),
            bounded_message(format_args!(
                "measured run ID mismatch: got {:?}",
                data.run_id
            ))
        );
        ensure!(
            data.input_hash == self.input_hash,
            "measured input hash mismatch"
        );
        ensure!(
            data.build_id == self.manifest.build_id,
            "measured build mismatch"
        );
        ensure!(
            data.environment_id == self.manifest.environment_id,
            "measured environment mismatch"
        );
        ensure!(data.mode == self.manifest.mode, "measured mode mismatch");
        ensure!(data.elapsed_ns > 0, "zero elapsed time");
        let n = self.manifest.config.requests_per_worker;
        let mut cells = self.input.initial.clone();
        let requests = n * self.group.workers;
        let mut flips = [(0u32, 0u32); 32];
        // Successful hot increments must return a permutation of 1..=C.
        let mut seen = if self.group.workload == Workload::HotInc {
            vec![false; requests]
        } else {
            Vec::new()
        };
        ensure!(data.workers.len() == self.group.workers, "worker count");
        data.check_layout(&self.backend, self.group, &self.manifest.environment)?;
        for (id, w) in data.workers.iter().enumerate() {
            ensure!(
                w.worker == id && w.cpu == self.manifest.environment.cpus[id].id,
                "worker placement"
            );
            let mut blocked = 0u64;
            ensure!(
                w.successes.len() == n.div_ceil(64)
                    && w.values.len() == n
                    && w.attempts.len() == n
                    && w.conflicts.len() == n
                    && w.nonfinal_conflicts.len() == n
                    && w.terminal.len() == n
                    && w.operations.len() == n,
                "worker length"
            );
            if !n.is_multiple_of(64) {
                ensure!(w.successes[n / 64] >> (n % 64) == 0, "success padding");
            }
            let (mut commits, mut streak, mut longest) = (0, 0, 0);
            ensure!(
                w.latency.is_some() == (data.mode == Mode::Latency),
                "latency mode mismatch"
            );
            if let Some(latency) = &w.latency {
                latency.check(n, data.elapsed_ns)?;
            }
            let mut last_conflicts = BTreeMap::new();
            let mut failed_updates = 0;
            let mut last_increment = 0;
            for (i, op) in self.input.streams[id].requests.iter().enumerate() {
                let success = (w.successes[i / 64] >> (i % 64)) & 1 == 1;
                ensure!(success == w.values[i].is_some(), "success bit");
                ensure!(w.operations[i] == op.kind(), "operation mismatch");
                let a = w.attempts[i];
                ensure!(
                    (1..=self.limit).contains(&a)
                        && w.conflicts[i] == a - u32::from(success || w.terminal[i].is_blocked())
                        && w.nonfinal_conflicts[i] == a - 1,
                    "worker attempt counts"
                );
                match &w.terminal[i] {
                    Terminal::Committed if success => (),
                    terminal
                        if !success
                            && terminal.is_blocked()
                            && self.group.workload == Workload::Ring
                            && self.group.workers > 1 =>
                    {
                        blocked += 1;
                        streak = 0;
                        continue;
                    }
                    Terminal::RetryLimit(last) if !success => {
                        ensure!(
                            self.backend.permits(
                                self.group.workload,
                                self.group.workers,
                                op.kind(),
                                *last
                            ),
                            "invalid final conflict {last:?}"
                        );
                        *last_conflicts.entry(*last).or_default() += 1;
                    }
                    reason => anyhow::bail!(bounded_message(format_args!(
                        "terminal mismatch {reason:?}"
                    ))),
                }
                if self.group.workers == 1 {
                    ensure!(a == 1 && success, "sequential failure or conflict");
                }
                let Some(value) = w.values[i] else {
                    ensure!(a == self.limit, "early retry limit");
                    if !op.kind().is_read_only() {
                        failed_updates += 1;
                    }
                    streak += 1;
                    longest = longest.max(streak);
                    continue;
                };
                streak = 0;
                commits += 1;
                match *op {
                    // Check both operations together once all worker lengths and outcomes are known.
                    Operation::Enqueue(..) | Operation::Dequeue(..) => (),
                    Operation::Contains8(_, key) => {
                        ensure!(
                            value == u32::from(key != 0),
                            "invalid contains8 result for worker {id} request {i}"
                        );
                    }
                    Operation::SwapFront(_) => {
                        ensure!(
                            value == 1,
                            "invalid swap-front result for worker {id} request {i}"
                        );
                    }
                    Operation::BitFlip(slot, bit) => {
                        ensure!(
                            slot == 0 && bit < 32 && value <= 1,
                            "invalid bit-flip result"
                        );
                        if self.group.workers == 1 {
                            ensure!(value == (cells[0] >> bit) & 1, "sequential old bit");
                        }
                        let (count, ones) = &mut flips[bit as usize];
                        *count += 1;
                        *ones += value;
                        cells[0] ^= 1 << bit;
                    }
                    Operation::Sum8(base) => {
                        // Preflight restricts the base to 0, 8, ..., 1016.
                        ensure!(
                            value == 8 * base as u32 + 28,
                            "invalid sum8 result for worker {id} request {i} base {base}"
                        );
                    }
                    Operation::Read8(slots) => {
                        // Mixed transfers never cross an eight-account group.
                        ensure!(
                            slots.iter().map(|&j| self.input.initial[j]).sum::<u32>() == value,
                            "read sum"
                        );
                    }
                    Operation::Increment(slot) => {
                        cells[slot] += 1;
                        ensure!(
                            value > last_increment && (value as usize) <= requests,
                            "invalid increment return"
                        );
                        last_increment = value;
                        if self.group.workload == Workload::HotInc {
                            ensure!(
                                !std::mem::replace(&mut seen[value as usize - 1], true),
                                "duplicate counter"
                            );
                        }
                        if self.group.workers == 1 || self.group.workload == Workload::PrivateInc {
                            ensure!(value == cells[slot], "incorrect counter");
                        }
                    }
                    Operation::Transfer(from, to, amount) => {
                        cells[from] -= amount;
                        cells[to] += amount;
                        if self.group.workers == 1 {
                            ensure!(value == cells[from], "sequential balance");
                        }
                    }
                }
            }
            ensure!(
                w.errors.len() == usize::from(blocked != 0)
                    && w.errors.get("WouldBlock").copied().unwrap_or_default() == blocked,
                bounded_message(format_args!("unexpected errors {:?}", w.errors))
            );
            ensure!(
                w.commits == commits
                    && w.retry_limit == n as u64 - commits - blocked
                    && w.longest_retry_limit_streak == longest,
                "worker totals"
            );
            ensure!(
                last_conflicts == w.last_conflicts,
                "terminal conflict histogram"
            );
            #[cfg(feature = "diagnostic")]
            w.diagnostic.check(self, w, data.elapsed_ns)?;
            check_conflicts(&self.backend, self.group.workload, w, n, failed_updates)?;
        }
        // The first strong CAS on a fresh Global Lock succeeds. Every
        // workload can commit from its initial state, including both
        // operations on the half-full ring. Individual workers can starve.
        ensure!(
            self.backend.id != GlobalLock::ID || data.workers.iter().any(|w| w.commits != 0),
            "no Global Lock commit"
        );
        if self.group.workload == Workload::Ring {
            return ring::check(self.input, data, cells);
        }
        if self.group.workload == Workload::List8 {
            list8::check(self.input, data, &mut cells)?;
        }
        ensure!(data.final_cells == cells, "final cell mismatch");
        if self.group.workload == Workload::BitFlip {
            for (bit, (count, ones)) in flips.into_iter().enumerate() {
                ensure!(ones == count / 2, "old bit count mismatch for bit {bit}");
            }
        }
        if self.group.workload == Workload::HotInc {
            ensure!(
                seen[..cells[0] as usize].iter().all(|v| *v),
                "missing counter"
            );
        }
        if matches!(self.group.workload, Workload::Transfer | Workload::Mixed) {
            if self.group.workers > 1 {
                check_parallel_balances(self.input, &data.workers)?;
            }
            let sum = |a: &[u32]| a.iter().map(|&v| u64::from(v)).sum::<u64>();
            ensure!(sum(&cells) == sum(&self.input.initial), "total balance");
        }
        Ok(())
    }

    // Only called with freshly measured data or after check() has bounded
    // every per-request field. Never sum unchecked counts from a run row.
    pub fn row(&self, data: &Measurement, ok: bool, archive: Archive) -> Run {
        let g = self.group;
        let m = self.manifest;
        let mut other_errors = BTreeMap::new();
        let mut read_commits = 0;
        for (worker, stream) in data.workers.iter().zip(&self.input.streams) {
            for (key, value) in &worker.errors {
                *other_errors.entry(key.clone()).or_default() += value;
            }
            read_commits += worker
                .values
                .iter()
                .zip(&stream.requests)
                .filter(|(v, op)| v.is_some() && op.kind().is_read_only())
                .count() as u64;
        }
        Run {
            schema_version: m.schema_version,
            run_id: self.id(),
            environment_id: m.environment_id.clone(),
            backend: self.backend.id.into(),
            measured_id: data.measured_id.clone(),
            version_bits: data.version_bits,
            backend_version_bits: data.backend_version_bits,
            writer_id_bits: data.writer_id_bits,
            backend_config: self.backend.config.into(),
            mode: m.mode,
            execution: "aot".into(),
            generator_id: m.build.generator_id.clone(),
            build_id: m.build_id.clone(),
            program_hash: g.workload.program().1,
            budget_mode: "static".into(),
            instruction_budget: m.config.instruction_budget,
            workload: g.workload,
            input_hash: self.input_hash.into(),
            seed: g.seed,
            run_order: self.order,
            workers: g.workers,
            read_cap: g.workload.read_cap(),
            write_cap: m.config.write_cap,
            max_attempts: self.limit,
            elapsed_ns: data.elapsed_ns,
            requests: (g.workers * m.config.requests_per_worker) as u64,
            attempts: data
                .workers
                .iter()
                .flat_map(|w| &w.attempts)
                .map(|&a| u64::from(a))
                .sum(),
            commits: data.workers.iter().map(|w| w.commits).sum(),
            conflicts: data
                .workers
                .iter()
                .flat_map(|w| &w.conflicts)
                .map(|&a| u64::from(a))
                .sum(),
            retry_limit: data.workers.iter().map(|w| w.retry_limit).sum(),
            other_errors,
            invariant_ok: ok,
            status: if ok { "ok" } else { "failed" }.into(),
            read_commits,
            min_worker_commits: data.workers.iter().map(|w| w.commits).min().unwrap_or(0),
            max_retry_streak: data
                .workers
                .iter()
                .map(|w| w.longest_retry_limit_streak)
                .max()
                .unwrap_or(0),
            details_sha256: archive.sha256,
            details_compression: archive.compression,
        }
    }

    // Do not repair a run from another experiment by silently repeating
    // the measurements under the current configuration.
    pub fn check_origin(&self, run: &Run) -> Result<()> {
        let m = self.manifest;
        ensure!(
            run.schema_version == m.schema_version
                && run.run_id == self.id()
                && run.mode == m.mode
                && run.backend == self.backend.id
                && run.version_bits == m.config.version_bits
                && run.backend_version_bits == self.backend.backend_version_bits
                && run.writer_id_bits == self.backend.writer_id_bits
                && run.measured_id == self.backend.measured_id
                && run.backend_config == self.backend.config
                && run.run_order == self.order
                && run.workload == self.group.workload
                && run.workers == self.group.workers
                && run.seed == self.group.seed
                && run.max_attempts == self.limit
                && run.build_id == m.build_id
                && run.environment_id == m.environment_id
                && run.program_hash == self.group.workload.program().1
                && run.input_hash == self.input_hash
                && run.generator_id == m.build.generator_id
                && run.execution == m.config.execution
                && run.instruction_budget == m.config.instruction_budget
                && run.budget_mode == m.config.budget_mode
                && run.read_cap == m.config.read_cap
                && run.write_cap == m.config.write_cap,
            "run {} has incompatible build, environment, order or input",
            run.run_id
        );
        Ok(())
    }

    // Check the failure status before opening a potentially missing detail file.
    pub fn check_row(&self, run: &Run) -> Result<()> {
        ensure!(
            run.backend == self.backend.id
                && run.measured_id == self.backend.measured_id
                && run.version_bits == self.manifest.config.version_bits
                && run.backend_version_bits == self.backend.backend_version_bits
                && run.writer_id_bits == self.backend.writer_id_bits,
            bounded_message(format_args!(
                "run backend mismatch: expected {}, got {:?}",
                self.backend.id, run.backend
            ))
        );
        ensure!(
            run.backend_config == self.backend.config,
            "backend configuration mismatch"
        );
        ensure!(
            run.run_order == self.order,
            "run order mismatch: expected {}, got {}",
            self.order,
            run.run_order
        );
        ensure!(
            run.status == "ok"
                && run.invariant_ok
                && (run.other_errors.is_empty()
                    || (self.group.workload == Workload::Ring
                        && self.group.workers > 1
                        && run.other_errors.len() == 1
                        && run.other_errors.contains_key("WouldBlock"))),
            bounded_message(format_args!(
                "unexpected status={:?}, invariant_ok={}, other_errors={:?}",
                run.status, run.invariant_ok, run.other_errors
            ))
        );
        let q = u128::from(run.requests);
        let a = u128::from(run.attempts);
        let c = u128::from(run.commits);
        let blocked = u128::from(
            run.other_errors
                .get("WouldBlock")
                .copied()
                .unwrap_or_default(),
        );
        ensure!(
            q == c + u128::from(run.retry_limit) + blocked
                && a == c + u128::from(run.conflicts) + blocked
                && q <= a
                && a <= q * u128::from(self.limit),
            "count identities failed Q={q} A={a} C={c} L={} F={} B={blocked}",
            run.retry_limit,
            run.conflicts
        );
        Ok(())
    }

    pub fn check_details(
        &self,
        run: &Run,
        data: &Measurement,
        details_sha256: String,
    ) -> Result<()> {
        self.check(data)?;
        let expected = self.row(
            data,
            true,
            Archive {
                sha256: details_sha256,
                compression: run.details_compression.clone(),
            },
        );
        ensure!(
            run.program_hash == expected.program_hash,
            "program hash mismatch"
        );
        ensure!(run.input_hash == expected.input_hash, "input hash mismatch");
        ensure!(
            run.generator_id == expected.generator_id,
            "generator mismatch"
        );
        ensure!(run.build_id == expected.build_id, "build mismatch");
        ensure!(
            run.environment_id == expected.environment_id,
            "environment mismatch"
        );
        ensure!(
            run.details_sha256 == expected.details_sha256,
            "worker data hash mismatch"
        );
        ensure!(
            *run == expected,
            "run conditions, timing, counts or worker data mismatch"
        );
        Ok(())
    }
}

fn check_conflicts(
    backend: &Registration,
    workload: Workload,
    worker: &Worker,
    n: usize,
    failed_updates: u64,
) -> Result<()> {
    let allowed = (backend.terminal_conflicts)(workload);
    // A successful request can still have retried. Its attempt count
    // was checked against the per-request conflict count above.
    if allowed.is_empty() {
        ensure!(
            worker.conflicts.iter().all(|&count| count == 0),
            "unexpected conflict for {}",
            workload.name()
        );
    }
    let mut limits = 0u64;
    let mut update_only = 0u64;
    for (reason, &count) in &worker.last_conflicts {
        let kind = allowed
            .iter()
            .find(|allowed| *allowed == reason)
            .filter(|_| (1..=n as u64).contains(&count))
            .with_context(|| format!("invalid terminal conflict {reason:?} (count {count})"))?;
        limits += count;
        if backend.update_only_conflicts.contains(kind) {
            update_only += count;
        }
    }
    ensure!(limits == worker.retry_limit, "terminal conflicts");
    // Cross-check the aggregate histogram independently of individual outcomes.
    ensure!(
        update_only <= failed_updates,
        "worker {} has {update_only} update-only conflicts for {failed_updates} failed updates",
        worker.worker
    );
    Ok(())
}

// Each transfer sees all earlier successful operations of its own worker.
// Any subset of other workers' credits and debits might precede it.
// This necessary condition does not infer a serialization order.
fn check_parallel_balances(input: &Input, workers: &[Worker]) -> Result<()> {
    #[derive(Clone, Copy, Default)]
    struct Flow {
        credits: u32,
        debits: u32,
    }
    let mut totals = vec![Flow::default(); input.initial.len()];
    let mut by_worker = vec![totals.clone(); workers.len()];
    for ((worker, stream), flows) in workers.iter().zip(&input.streams).zip(&mut by_worker) {
        for (result, op) in worker.values.iter().zip(&stream.requests) {
            if let (Some(_), &Operation::Transfer(from, to, amount)) = (result, op) {
                totals[from].debits += amount;
                totals[to].credits += amount;
                flows[from].debits += amount;
                flows[to].credits += amount;
            }
        }
    }
    for ((worker, stream), flows) in workers.iter().zip(&input.streams).zip(by_worker) {
        let mut local = input.initial.clone();
        for (i, (result, op)) in worker.values.iter().zip(&stream.requests).enumerate() {
            if let (&Some(value), &Operation::Transfer(from, to, amount)) = (result, op) {
                local[from] -= amount;
                local[to] += amount;
                let min = local[from] - (totals[from].debits - flows[from].debits);
                let max = local[from] + (totals[from].credits - flows[from].credits);
                ensure!(
                    (min..=max).contains(&value),
                    "worker {} request {i}: transfer balance {value} outside {min}..={max}",
                    worker.worker
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        input::Stream,
        measure::{Reason::*, lookup},
    };

    #[test]
    fn two_workers_can_exhaust_an_allowed_conflict_only() {
        let backend = lookup("global-try", 64).unwrap();
        let committed = Worker {
            commits: 2,
            ..Worker::default()
        };
        let mut contender = Worker {
            worker: 1,
            commits: 1,
            retry_limit: 1,
            last_conflicts: [(Begin, 1)].into(),
            ..Worker::default()
        };
        check_conflicts(&backend, Workload::Read8, &committed, 2, 0).unwrap();
        check_conflicts(&backend, Workload::Read8, &contender, 2, 0).unwrap();
        contender.last_conflicts = [(Read, 1)].into();
        assert!(check_conflicts(&backend, Workload::Read8, &contender, 2, 0).is_err());
    }

    #[test]
    fn optimistic_read_only_workloads_forbid_even_successful_retries() {
        let mut worker = Worker {
            commits: 2,
            conflicts: vec![0, 0],
            attempts: vec![1, 1],
            ..Worker::default()
        };
        let backends = [
            lookup("tl2-bounded", 64).unwrap(),
            lookup("norec-bounded", 64).unwrap(),
            lookup("dctl-bounded", 64).unwrap(),
            lookup("dcotl-bounded", 64).unwrap(),
            lookup("multiverse-bounded", 64).unwrap(),
        ];
        for backend in &backends {
            check_conflicts(backend, Workload::Read8, &worker, 2, 0).unwrap();
        }
        worker.conflicts[1] = 1;
        worker.attempts[1] = 2;
        for backend in &backends {
            assert!(check_conflicts(backend, Workload::Read8, &worker, 2, 0).is_err());
            check_conflicts(backend, Workload::Mixed, &worker, 2, 0).unwrap();
        }
        check_conflicts(
            &lookup("global-try", 64).unwrap(),
            Workload::Read8,
            &worker,
            2,
            0,
        )
        .unwrap();
    }

    #[test]
    fn terminal_conflicts_depend_on_the_shared_cells_and_protocol() {
        use Workload::*;
        let tl2 = lookup("tl2-bounded", 64).unwrap();
        let norec = lookup("norec-bounded", 64).unwrap();
        let dctl = lookup("dctl-bounded", 64).unwrap();
        let dcotl = lookup("dcotl-bounded", 64).unwrap();
        let two_plsf = lookup("2plsf-bounded", 64).unwrap();
        let multiverse = lookup("multiverse-bounded", 64).unwrap();
        for reason in [Begin, Read, WriteLock, Validation, ClockReservation] {
            let worker = Worker {
                retry_limit: 1,
                last_conflicts: [(reason, 1)].into(),
                conflicts: vec![1],
                attempts: vec![1],
                ..Worker::default()
            };
            let sequence_conflict = reason != ClockReservation;
            for (workload, valid_tl2, valid_norec) in [
                (Read8, false, false),
                (PrivateInc, reason == ClockReservation, sequence_conflict),
                (
                    HotInc,
                    matches!(reason, Read | WriteLock | Validation),
                    matches!(reason, Begin | Read | Validation),
                ),
                (Transfer, reason != Begin, sequence_conflict),
                (Mixed, reason != Begin, sequence_conflict),
            ] {
                let valid_dcotl = matches!(workload, HotInc | Transfer | Mixed)
                    && matches!(reason, Read | WriteLock | Validation);
                let valid_dctl = matches!(workload, HotInc | Transfer | Mixed)
                    && matches!(reason, Read | WriteLock);
                for (backend, valid) in [
                    (&tl2, valid_tl2),
                    (&norec, valid_norec),
                    (&dctl, valid_dctl),
                    (&dcotl, valid_dcotl),
                    (&two_plsf, reason == Begin || valid_dctl),
                    (&multiverse, workload != Read8 && sequence_conflict),
                ] {
                    assert_eq!(
                        check_conflicts(
                            backend,
                            workload,
                            &worker,
                            1,
                            u64::from(workload != Read8)
                        )
                        .is_ok(),
                        valid,
                        "{} {workload:?} {reason:?}",
                        backend.id
                    );
                }
            }
        }
    }

    #[test]
    fn mixed_update_only_conflicts_require_distinct_failed_transfers() {
        let tl2 = lookup("tl2-bounded", 64).unwrap();
        let norec = lookup("norec-bounded", 64).unwrap();
        let dctl = lookup("dctl-bounded", 64).unwrap();
        let dcotl = lookup("dcotl-bounded", 64).unwrap();
        let two_plsf = lookup("2plsf-bounded", 64).unwrap();
        let multiverse = lookup("multiverse-bounded", 64).unwrap();
        let global = lookup("global-try", 64).unwrap();
        let mut worker = Worker {
            retry_limit: 1,
            ..Worker::default()
        };
        for (backend, reason, valid_for_read) in [
            (&dctl, WriteLock, false),
            (&dctl, Read, true),
            (&dcotl, WriteLock, false),
            (&dcotl, Validation, false),
            (&dcotl, Read, true),
            (&two_plsf, WriteLock, false),
            (&two_plsf, Begin, true),
            (&two_plsf, Read, true),
            (&multiverse, Read, true),
            (&multiverse, Begin, true),
            (&multiverse, Validation, false),
            (&multiverse, WriteLock, false),
            (&tl2, WriteLock, false),
            (&tl2, ClockReservation, false),
            (&tl2, Validation, false),
            (&norec, WriteLock, false),
            (&norec, Validation, true),
            (&global, Begin, true),
        ] {
            worker.last_conflicts = [(reason, 1)].into();
            assert_eq!(
                check_conflicts(backend, Workload::Mixed, &worker, 10, 0).is_ok(),
                valid_for_read,
                "{} {reason:?}",
                backend.id
            );
            check_conflicts(backend, Workload::Mixed, &worker, 10, 1).unwrap();
        }

        worker.retry_limit = 4;
        worker.last_conflicts = [(Read, 1), (WriteLock, 2), (Validation, 1)].into();
        assert!(check_conflicts(&tl2, Workload::Mixed, &worker, 30, 2).is_err());
        check_conflicts(&tl2, Workload::Mixed, &worker, 30, 3).unwrap();
        check_conflicts(&norec, Workload::Mixed, &worker, 30, 2).unwrap();
        assert!(check_conflicts(&norec, Workload::Mixed, &worker, 30, 1).is_err());
    }

    #[test]
    fn parallel_transfer_bounds_count_own_prefix_and_only_committed_peers() {
        use Operation::Transfer;
        let input = Input {
            initial: vec![100, 100, 100],
            streams: vec![
                Stream {
                    worker: 0,
                    requests: vec![Transfer(0, 1, 1), Transfer(1, 0, 1), Transfer(1, 0, 1)],
                },
                Stream {
                    worker: 1,
                    requests: vec![Transfer(2, 1, 1), Transfer(2, 1, 1), Transfer(1, 2, 1)],
                },
            ],
        };
        let mut workers = [
            Worker {
                values: vec![Some(99), Some(101), Some(99)],
                ..Worker::default()
            },
            Worker {
                worker: 1,
                values: vec![Some(99), None, Some(100)],
                ..Worker::default()
            },
        ];
        check_parallel_balances(&input, &workers).unwrap();
        // No other worker touches account zero.
        workers[0].values[0] = Some(100);
        assert!(check_parallel_balances(&input, &workers).is_err());
        workers[0].values[0] = Some(99);
        // The aborted deposit cannot fund the second debit.
        workers[0].values[2] = Some(101);
        assert!(check_parallel_balances(&input, &workers).is_err());
        workers[0].values[2] = Some(97);
        assert!(check_parallel_balances(&input, &workers).is_err());
        workers[0].values[2] = Some(98);
        check_parallel_balances(&input, &workers).unwrap();
    }
}

#[test]
fn bit_flip_retry_reasons_allow_restored_words_but_no_clock_race() {
    use crate::measure::{Reason::*, lookup};
    for reason in [Begin, Read, WriteLock, Validation, ClockReservation] {
        for (id, valid) in [
            ("global-try", reason == Begin),
            (
                "tl2-bounded",
                matches!(reason, Read | WriteLock | Validation),
            ),
            ("norec-bounded", reason != ClockReservation),
        ] {
            let backend = lookup(id, 64).unwrap();
            assert_eq!(
                backend.permits(Workload::BitFlip, 2, crate::input::Kind::BitFlip, reason),
                valid,
                "{id} {reason:?}"
            );
        }
    }
}
