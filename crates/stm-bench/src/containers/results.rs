//! Save raw per-request latency, all conflict stages and the paired input
//! digest. Recreate the full schedule before emitting any summaries.
use super::{Action, Environment, Job, Method, REQUESTS, Request, SEEDS, run, schedule};
use crate::{metadata::binary_sha256, stats::quantile};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    environment: Environment,
    binary_sha256: String,
    runs_sha256: String,
    requests_per_worker: usize,
    version_bits: u32,
    explicit_layout: bool,
    generator_revision: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Row {
    job: Job,
    seed: u32,
    input_sha256: String,
    elapsed_ns: u64,
    pub(super) start_offsets_ns: Vec<u64>,
    pub(super) success: u32,
    pub(super) committed: Vec<u64>,
    pub(super) attempts: u32,
    pub(super) conflicts: [u32; 5],
    pub(super) retry_limit: [u32; 5],
    pub(super) delays_ns: Vec<u64>,
}

fn input_digest(stream: &[[Request; REQUESTS]]) -> String {
    let mut hash = Sha256::new();
    for op in stream.iter().flatten() {
        hash.update([op.lane as u8, op.action as u8]);
        hash.update(op.key.to_le_bytes());
    }
    crate::hex(hash.finalize())
}

impl Row {
    pub(super) fn new(
        job: Job,
        seed: u32,
        stream: &[[Request; REQUESTS]],
        elapsed_ns: u64,
    ) -> Self {
        Self {
            job,
            seed,
            input_sha256: input_digest(stream),
            elapsed_ns,
            start_offsets_ns: vec![],
            success: 0,
            committed: vec![],
            attempts: 0,
            conflicts: [0; 5],
            retry_limit: [0; 5],
            delays_ns: vec![],
        }
    }

    pub(super) fn verify(&self, job: Job, seed: u32) -> Result<()> {
        ensure!(
            self.job == job && self.seed == seed,
            "unexpected schedule position"
        );
        ensure!(
            self.input_sha256 == input_digest(&job.stream(seed)),
            "input mismatch"
        );
        let n = (REQUESTS * job.workers) as u64;
        let attempts = u64::from(self.attempts);
        let limit = u64::from(job.attempts);
        let commits = u64::from(self.success);
        ensure!(
            self.committed.len() * 64 == n as usize
                && self.committed.iter().map(|m| m.count_ones()).sum::<u32>() == self.success,
            "commit mask mismatch"
        );
        let conflicts = self.conflicts.iter().copied().map(u64::from).sum::<u64>();
        let terminal = self.retry_limit.iter().copied().map(u64::from).sum::<u64>();
        ensure!(
            n == commits + terminal
                && attempts == commits + conflicts
                && (commits + limit * terminal..=n * limit).contains(&attempts),
            "outcome mismatch"
        );
        ensure!(
            self.conflicts
                .iter()
                .zip(self.retry_limit)
                .all(|(&c, r)| r <= c),
            "unrecorded final conflict"
        );
        use stm::ConflictReason::{Begin, ClockReservation};
        let permitted = match job.method {
            Method::SingleMutex | Method::SplitMutex => conflicts == 0,
            Method::GlobalLock => conflicts == u64::from(self.conflicts[Begin as usize]),
            Method::Tl2 => self.conflicts[Begin as usize] == 0,
            Method::Norec => self.conflicts[ClockReservation as usize] == 0,
        };
        ensure!(
            permitted && (job.workers > 1 || conflicts == 0),
            "impossible conflict reason or worker count"
        );
        ensure!(
            self.elapsed_ns > 0 && self.delays_ns.len() == if job.latency { n as usize } else { 0 },
            "wrong mode or sample count"
        );
        ensure!(
            self.start_offsets_ns.len() == job.workers
                && self.start_offsets_ns.contains(&0)
                && self.start_offsets_ns.iter().all(|&n| n <= self.elapsed_ns),
            "invalid worker start times"
        );
        for (worker, &offset) in self
            .delays_ns
            .as_chunks::<REQUESTS>()
            .0
            .iter()
            .zip(&self.start_offsets_ns)
        {
            ensure!(
                worker.iter().map(|&v| u128::from(v)).sum::<u128>()
                    <= u128::from(self.elapsed_ns - offset),
                "invalid worker timings"
            );
        }
        Ok(())
    }
}

pub(super) fn measure(out: &Path) -> Result<()> {
    ensure!(
        !cfg!(feature = "diagnostic"),
        "use the standard benchmark binary"
    );
    let environment = Environment::inspect_all()?;
    fs::create_dir(out).context("use a new results directory")?;
    let mut runs = BufWriter::new(fs::File::create_new(out.join("runs.jsonl"))?);
    let mut digest = Sha256::new();
    let mut rows = 0;
    schedule(environment.cpus.len(), |job, seed| {
        let row = run(&environment, job, seed).with_context(|| format!("{job:?}, seed {seed}"))?;
        let mut line = serde_json::to_vec(&row)?;
        line.push(b'\n');
        digest.update(&line);
        runs.write_all(&line)?;
        rows += 1;
        if rows % 1920 == 0 {
            eprintln!("{rows} rows");
        }
        Ok(())
    })?;
    runs.flush()?;
    let manifest = Manifest {
        environment,
        binary_sha256: binary_sha256()?,
        runs_sha256: crate::hex(digest.finalize()),
        requests_per_worker: REQUESTS,
        version_bits: 64,
        explicit_layout: cfg!(feature = "explicit-layout"),
        generator_revision: env!("GENERATOR_REVISION").into(),
    };
    serde_json::to_writer_pretty(fs::File::create_new(out.join("manifest.json"))?, &manifest)?;
    Ok(())
}

#[derive(Default)]
struct Group {
    success: Vec<f64>,
    // Counts cover all seeds. Rates and percentiles are reduced per seed.
    read_commits: u64,
    update_commits: u64,
    read_success: Vec<f64>,
    update_success: Vec<f64>,
    update_rate: Vec<f64>,
    committed_update_p99: Vec<f64>,
    rate: Vec<f64>,
    skew: Vec<f64>,
    latency: [Vec<f64>; 3],
    committed_latency: [Vec<f64>; 3],
    conflicts: [u64; 5],
    retry_limit: [u64; 5],
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_unstable_by(f64::total_cmp);
    quantile(&values, 0.5)
}

impl Group {
    fn add(&mut self, mut row: Row) {
        let requests = (REQUESTS * row.job.workers) as f64;
        self.skew
            .push(*row.start_offsets_ns.iter().max().unwrap() as f64);
        self.success.push(f64::from(row.success) / requests);
        let mut updates = 0u32;
        let mut committed_updates = 0u32;
        let mut update_delays = Vec::new();
        for (i, op) in row.job.stream(row.seed).iter().flatten().enumerate() {
            if op.action == Action::Update {
                updates += 1;
                if row.committed[i / 64] & (1 << (i % 64)) != 0 {
                    committed_updates += 1;
                    if row.job.latency {
                        update_delays.push(row.delays_ns[i] as f64);
                    }
                }
            }
        }
        let committed_reads = row.success - committed_updates;
        self.read_commits += u64::from(committed_reads);
        self.update_commits += u64::from(committed_updates);
        self.read_success
            .push(f64::from(committed_reads) / (requests - f64::from(updates)));
        self.update_success
            .push(f64::from(committed_updates) / f64::from(updates));
        if row.job.latency {
            update_delays.sort_unstable_by(f64::total_cmp);
            if let Some(v) = quantile(&update_delays, 0.99) {
                self.committed_update_p99.push(v);
            }
            let mut successful: Vec<_> = row
                .delays_ns
                .iter()
                .enumerate()
                .filter_map(|(i, &n)| {
                    (row.committed[i / 64] & (1 << (i % 64)) != 0).then_some(n as f64)
                })
                .collect();
            successful.sort_unstable_by(f64::total_cmp);
            for (series, q) in self.committed_latency.iter_mut().zip([0.5, 0.95, 0.99]) {
                if let Some(v) = quantile(&successful, q) {
                    series.push(v);
                }
            }
            let mut samples: Vec<_> = row.delays_ns.drain(..).map(|n| n as f64).collect();
            samples.sort_unstable_by(f64::total_cmp);
            for (series, q) in self.latency.iter_mut().zip([0.5, 0.95, 0.99]) {
                series.push(quantile(&samples, q).unwrap());
            }
        } else {
            self.rate
                .push(f64::from(row.success) * 1e9 / row.elapsed_ns as f64);
            self.update_rate
                .push(f64::from(committed_updates) * 1e9 / row.elapsed_ns as f64);
        }
        for i in 0..5 {
            self.conflicts[i] += u64::from(row.conflicts[i]);
            self.retry_limit[i] += u64::from(row.retry_limit[i]);
        }
    }
}

// A generator revision alone cannot distinguish changes to the workload,
// chosen log capacities, or the explicit-layout comparison binary.
fn check_build(binary: &str, revision: &str, explicit: bool) -> Result<()> {
    ensure!(
        explicit == cfg!(feature = "explicit-layout"),
        "container layout mismatch"
    );
    ensure!(
        revision == env!("GENERATOR_REVISION"),
        "container generator mismatch"
    );
    ensure!(binary == binary_sha256()?, "container binary mismatch");
    Ok(())
}

pub(super) fn inspect(out: &Path, summarize: bool) -> Result<()> {
    let manifest: Manifest = serde_json::from_slice(&fs::read(out.join("manifest.json"))?)?;
    manifest.environment.check(false)?;
    ensure!(
        manifest.version_bits == 64 && manifest.requests_per_worker == REQUESTS,
        "invalid suite metadata"
    );
    check_build(
        &manifest.binary_sha256,
        &manifest.generator_revision,
        manifest.explicit_layout,
    )?;
    let mut runs = BufReader::new(fs::File::open(out.join("runs.jsonl"))?);
    let mut digest = Sha256::new();
    let mut line = vec![];
    let mut groups: BTreeMap<Job, Group> = BTreeMap::new();
    let mut count = 0;
    schedule(manifest.environment.cpus.len(), |job, seed| {
        line.clear();
        runs.read_until(b'\n', &mut line)?;
        ensure!(line.last() == Some(&b'\n'), "missing or incomplete row");
        digest.update(&line);
        let row: Row = serde_json::from_slice(&line)?;
        row.verify(job, seed)?;
        if summarize {
            groups.entry(job).or_default().add(row);
        }
        count += 1;
        Ok(())
    })?;
    ensure!(
        runs.fill_buf()?.is_empty() && manifest.runs_sha256 == crate::hex(digest.finalize()),
        "trailing data or digest mismatch"
    );
    let mut stdout = std::io::stdout().lock();
    for (job, group) in groups {
        let [p50, p95, p99] = group.latency.map(median);
        let committed_latency_seeds = group.committed_latency[0].len();
        let [c50, c95, c99] = group.committed_latency.map(median);
        let summary = serde_json::json!({
            "binary_sha256":manifest.binary_sha256, "runs_sha256":manifest.runs_sha256,
            "explicit_layout":manifest.explicit_layout, "generator_revision":manifest.generator_revision,
            "job":job,"seeds":SEEDS,"median_success":median(group.success),
            "median_commits_per_s":median(group.rate),
            "read_commits":group.read_commits,"update_commits":group.update_commits,
            "median_read_success":median(group.read_success),"median_update_success":median(group.update_success),
            "median_update_commits_per_s":median(group.update_rate),
            "committed_update_latency_seeds":group.committed_update_p99.len(),
            "median_committed_update_p99_ns":median(group.committed_update_p99),
            "median_start_skew_ns":median(group.skew),
            "median_p50_ns":p50,"median_p95_ns":p95,"median_p99_ns":p99,
            "committed_latency_seeds":committed_latency_seeds,
            "median_committed_p50_ns":c50,"median_committed_p95_ns":c95,"median_committed_p99_ns":c99,
            "conflicts":group.conflicts,"retry_limit":group.retry_limit,
        });
        writeln!(stdout, "{summary}")?;
    }
    eprintln!("verified {count} container trials");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::containers::{Profile, Work};

    #[test]
    fn container_archive_requires_the_measured_build() -> Result<()> {
        let explicit = cfg!(feature = "explicit-layout");
        let revision = env!("GENERATOR_REVISION");
        let mut binary = binary_sha256()?;
        check_build(&binary, revision, explicit)?;
        assert!(check_build(&binary, revision, !explicit).is_err());
        assert!(check_build(&binary, "different generator", explicit).is_err());
        let different = if binary.starts_with('0') { "1" } else { "0" };
        binary.replace_range(..1, different);
        assert!(check_build(&binary, revision, explicit).is_err());
        Ok(())
    }

    #[test]
    fn separate_success_rates_follow_the_worker_order_and_mask() {
        for latency in [false, true] {
            let job = Job {
                work: Work::Set(4, true),
                method: Method::Tl2,
                profile: Profile::HotBalanced,
                attempts: 1,
                workers: 2,
                latency,
            };
            let stream = job.stream(4);
            let mut row = Row::new(job, 4, &stream, 1_000_000_000);
            row.start_offsets_ns = vec![0, 1];
            row.committed = vec![0; 2 * REQUESTS / 64];
            for (i, op) in stream.iter().flatten().enumerate() {
                let update = op.action == Action::Update;
                let success = !update || i >= REQUESTS;
                if success {
                    row.committed[i / 64] |= 1 << (i % 64);
                    row.success += 1;
                }
                if latency {
                    row.delays_ns.push(match (update, success) {
                        (true, true) => 11,
                        (true, false) => 1000,
                        _ => 3,
                    });
                }
            }
            row.attempts = 2 * REQUESTS as u32;
            row.conflicts[1] = row.attempts - row.success;
            row.retry_limit = row.conflicts;
            row.verify(job, 4).unwrap();
            let mut group = Group::default();
            group.add(row);
            assert_eq!(group.read_commits, REQUESTS as u64);
            assert_eq!(group.update_commits, REQUESTS as u64 / 2);
            assert_eq!(group.read_success, [1.0]);
            assert_eq!(group.update_success, [0.5]);
            assert_eq!(
                median(group.update_rate),
                (!latency).then_some(REQUESTS as f64 / 2.0)
            );
            assert_eq!(median(group.committed_update_p99), latency.then_some(11.0));
        }
    }

    #[test]
    fn rejects_conflicts_impossible_for_the_method() {
        for (method, forbidden) in [
            (Method::SingleMutex, 0),
            (Method::SplitMutex, 1),
            (Method::GlobalLock, 4),
            (Method::Tl2, 0),
            (Method::Norec, 3),
        ] {
            let job = Job {
                work: Work::Queue,
                method,
                profile: Profile::HotBalanced,
                attempts: 1,
                workers: 2,
                latency: false,
            };
            let mut row = Row::new(job, 1, &job.stream(1), 100);
            row.start_offsets_ns = vec![0, 1];
            row.attempts = 2 * REQUESTS as u32;
            row.success = row.attempts - 1;
            row.committed = vec![u64::MAX; 2 * REQUESTS / 64];
            row.committed[0] -= 1;
            row.conflicts[forbidden] = 1;
            row.retry_limit = row.conflicts;
            assert!(row.verify(job, 1).is_err());
        }
    }

    #[test]
    fn rejects_wrong_input_conflict_counts_and_sample_modes() {
        let job = Job {
            work: Work::Queue,
            method: Method::Tl2,
            profile: Profile::HotBalanced,
            attempts: 8,
            workers: 2,
            latency: false,
        };
        let mut row = Row::new(job, 1, &job.stream(1), 5000);
        row.start_offsets_ns = vec![0, 100];
        row.success = 2 * REQUESTS as u32;
        row.committed = vec![u64::MAX; 2 * REQUESTS / 64];
        row.attempts = row.success;
        row.verify(job, 1).unwrap();
        row.start_offsets_ns[1] = 5001;
        assert!(row.verify(job, 1).is_err());
        row.start_offsets_ns[1] = 100;
        row.input_sha256 = input_digest(&job.stream(2));
        assert!(row.verify(job, 1).is_err());
        row.input_sha256 = input_digest(&job.stream(1));
        row.conflicts[3] = 2;
        assert!(row.verify(job, 1).is_err());
        row.attempts += 2;
        row.verify(job, 1).unwrap();
        row.delays_ns.push(10);
        assert!(row.verify(job, 1).is_err());
    }
}
