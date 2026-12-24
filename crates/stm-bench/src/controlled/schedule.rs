//! Protocol v1. Changing an experimental axis requires a new protocol, not
//! silently accepting a different comparison matrix in an existing plan.
use super::*;
use crate::archive_budget::{Estimate, FILE_OVERHEAD, frame_space};
use crate::input::{SplitMix64, check_counter_bound};
use crate::metadata::audit::Audit;
use sha2::{Digest, Sha256};
use stm_workloads::explicit::batch;

const GENERATOR: &str =
    "batch-v1: splitmix64 seed xor worker<<32, shuffle xor 1<<63, salt mod 65521; LE u32";
#[cfg(test)]
const MAIN: &str = include_str!("../../../../bench/evaluation/main.toml");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Smoke {
    version_bits: u32,
    writer_id_bits: u32,
    design_version: u32,
    experiment: String,
    smoke: bool,
    requests_per_worker: usize,
    seed: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Stage {
    Smoke,
    Pilot,
    Length,
    Main,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    schema: String,
    source: String,
    pub stage: Stage,
    pub mode: Mode,
    calibration: Option<Calibration>,
    pub env: Environment,
    pub binary: String,
    pub build: String,
    pub g05: Option<Audit>,
    generator: String,
    compiler: String,
    mutex_source: String,
    programs: BTreeMap<String, (u64, u32, u32, u32)>,
    pub groups: Vec<Group>,
    overlaps: Vec<OverlapReport>,
    pub max_memory: u64,
    pub storage_bytes: u64,
    latency_row_bytes: u64,
    pub limit: u64,
}

fn programs() -> BTreeMap<String, (u64, u32, u32, u32)> {
    macro_rules! programs {
        ($($tx:ident),+) => { BTreeMap::from([$((stringify!($tx).into(), {
            use batch::$tx::*;
            (PROGRAM_HASH,K,READ_BOUND,WRITE_BOUND)
        })),+]) };
    }
    programs!(
        read16, write16, base4, base8, base, mix64, mix512, mix4096, mix32768
    )
}

pub(super) fn check_q(c: Condition, q: usize) -> Result<()> {
    ensure!(
        (1..=7).contains(&c.workers)
            && [4, 8, 16].contains(&c.u)
            && c.w <= c.u
            && [0, 50, 100].contains(&c.percent),
        "invalid condition"
    );
    ensure!(
        q > 0 && (c.percent != 50 || q.is_multiple_of(2)),
        "invalid per-worker count for {c:?}"
    );
    let requests = (q as u64)
        .checked_mul(c.workers as u64)
        .context("request count overflow")?;
    let attempts = requests.checked_mul(8).context("attempt count overflow")?;
    ensure!(
        requests <= (u64::from(u32::MAX) - 65520) / (2 * c.u as u64),
        "batch sum may overflow"
    );
    for id in BACKENDS {
        check_counter_bound(id, 64, requests, attempts)?;
    }
    Ok(())
}

fn pattern(c: Condition, worker: usize, shared: bool) -> [usize; 16] {
    let mut ids = std::array::from_fn(|i| worker * STRIDE + i);
    if shared {
        match c.overlap {
            Overlap::Disjoint => (),
            Overlap::Rw => ids[1] = ((worker + 1) % c.workers) * STRIDE,
            Overlap::Ww => {
                for (i, id) in ids[..c.w].iter_mut().enumerate() {
                    *id = 7 * STRIDE + i;
                }
            }
        }
    }
    ids
}

fn shuffle<T>(data: &mut [T], mut rng: SplitMix64) {
    for i in (1..data.len()).rev() {
        data.swap(i, rng.below(i + 1));
    }
}

// Only two address patterns exist per worker. Check each pattern once
// instead of comparing every pair of IDs in every request of all 16 rows.
fn stream(
    c: Condition,
    worker: usize,
    seed: u64,
    q: usize,
) -> Result<impl Iterator<Item = Request>> {
    let state = seed ^ ((worker as u64) << 32);
    let mut rng = SplitMix64(state);
    let mut shared = Vec::new();
    shared.try_reserve_exact(q)?;
    shared.resize(q, false);
    shared[..q * c.percent / 100].fill(true);
    shuffle(&mut shared, SplitMix64(state ^ (1 << 63)));
    let patterns = [pattern(c, worker, false), pattern(c, worker, true)];
    for ids in &patterns {
        let mut regions = 0u32;
        for (i, &id) in ids[..c.u].iter().enumerate() {
            ensure!(id < N && !ids[..i].contains(&id), "invalid batch cell");
            regions |= 1 << (id / STRIDE);
        }
        ensure!(regions.count_ones() <= 2, "too many regions");
    }
    Ok(shared.into_iter().map(move |is_shared| Request {
        ids: patterns[usize::from(is_shared)],
        salt: rng.below(65521) as u32,
        limit: 65520,
    }))
}

pub(super) fn generate(c: Condition, seed: u64, q: usize) -> Result<Vec<Vec<Request>>> {
    check_q(c, q)?;
    (0..c.workers)
        .map(|worker| {
            let mut input = Vec::new();
            input.try_reserve_exact(q)?;
            input.extend(stream(c, worker, seed, q)?);
            Ok(input)
        })
        .collect()
}

fn digest_inputs<I: Iterator<Item = Request>>(
    c: Condition,
    q: usize,
    worker_inputs: impl Fn(usize) -> Result<I>,
) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(GENERATOR);
    hash.update(serde_json::to_vec(&(c, N, STRIDE))?);
    hash.update([0; N * 4]);
    for worker in 0..c.workers {
        hash.update((worker as u32).to_le_bytes());
        hash.update((q as u64).to_le_bytes());
        for request in worker_inputs(worker)? {
            let mut bytes = [0u8; 72];
            for (dest, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(
                request.ids[..c.u]
                    .iter()
                    .map(|&id| id as u32)
                    .chain([request.salt, request.limit]),
            ) {
                *dest = value.to_le_bytes();
            }
            hash.update(&bytes[..(c.u + 2) * 4]);
        }
    }
    Ok(crate::hex(hash.finalize()))
}

pub(super) fn input_hash(c: Condition, inputs: &[Vec<Request>]) -> Result<String> {
    ensure!(
        inputs.len() == c.workers && inputs.iter().all(|v| v.len() == inputs[0].len()),
        "invalid worker counts"
    );
    digest_inputs(c, inputs[0].len(), |i| Ok(inputs[i].iter().copied()))
}

// Exact rational counts in the order WW, WR, RW, RR. Each numerator
// is divided by pairs, never by the observed number of conflicts.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct OverlapReport {
    condition: Condition,
    q: usize,
    pairs: u64,
    cells: [u64; 4],
    nonempty: [u64; 4],
}
fn overlap(c: Condition, q: usize) -> Result<OverlapReport> {
    check_q(c, q)?;
    let shared = q * c.percent / 100;
    let mut r = OverlapReport {
        condition: c,
        q,
        pairs: 0,
        cells: [0; 4],
        nonempty: [0; 4],
    };
    for a in 0..c.workers {
        for b in a + 1..c.workers {
            for x in [false, true] {
                for y in [false, true] {
                    let count = |s| {
                        if s {
                            shared as u64
                        } else {
                            (q - shared) as u64
                        }
                    };
                    let weight = count(x) * count(y);
                    if weight == 0 {
                        continue;
                    }
                    let left = pattern(c, a, x);
                    let right = pattern(c, b, y);
                    let mut n = [0u64; 4];
                    for (i, id) in left[..c.u].iter().enumerate() {
                        if let Some(j) = right[..c.u].iter().position(|other| other == id) {
                            n[2 * usize::from(i >= c.w) + usize::from(j >= c.w)] += 1;
                        }
                    }
                    r.pairs += weight;
                    for (i, v) in n.into_iter().enumerate() {
                        r.cells[i] += v * weight;
                        r.nonempty[i] += u64::from(v > 0) * weight;
                    }
                }
            }
        }
    }
    Ok(r)
}

fn jobs(seed: u64) -> Vec<Job> {
    let stm = BACKENDS.into_iter().flat_map(|backend| {
        [1, 8].map(|a| Job {
            backend: backend.into(),
            writer_id_bits: crate::writer::bits(backend, 64),
            attempts: Some(a),
        })
    });
    let all = stm
        .chain(MUTEXES.map(|backend| Job {
            backend: backend.into(),
            writer_id_bits: crate::writer::bits(backend, 64),
            attempts: None,
        }))
        .collect::<Vec<_>>();
    [0, 1, 15, 2, 14, 3, 13, 4, 12, 5, 11, 6, 10, 7, 9, 8]
        .into_iter()
        .map(|i| all[(i + (seed as usize - 1) % 16) % 16].clone())
        .collect()
}

pub(super) fn conditions(
    stage: Stage,
    mode: Mode,
    anchor: Option<Condition>,
) -> Result<Vec<Condition>> {
    use Overlap::*;
    let base = Condition {
        workers: 1,
        u: 16,
        w: 1,
        iterations: 0,
        overlap: Disjoint,
        percent: 0,
    };
    let mut cases = vec![];
    for workers in [1, 2, 4, 7] {
        for w in [0, 1, 16] {
            cases.push(Condition { workers, w, ..base });
        }
        if workers > 1 {
            for (overlap, w) in [(Rw, 1), (Ww, 1), (Ww, 16)] {
                for percent in [50, 100] {
                    cases.push(Condition {
                        workers,
                        w,
                        overlap,
                        percent,
                        ..base
                    });
                }
            }
        }
    }
    let longest = if stage == Stage::Smoke { 2 } else { 7 };
    let mut anchors = vec![
        base,
        Condition {
            workers: longest,
            ..base
        },
        Condition {
            workers: longest,
            overlap: Ww,
            percent: 100,
            ..base
        },
    ];
    if let Some(a) = anchor {
        ensure!(
            cases.contains(&a) && a.w == 1 && a.overlap != Disjoint && !anchors.contains(&a),
            "invalid extra anchor"
        );
        anchors.push(a);
    }
    if stage == Stage::Length {
        cases.clear();
    }
    if stage != Stage::Pilot {
        for a in anchors {
            for iterations in [64, 512, 4096, 32768] {
                cases.push(Condition { iterations, ..a });
            }
            for u in [4, 8] {
                cases.push(Condition { u, ..a });
            }
        }
    }
    cases.retain(|c| {
        if stage == Stage::Smoke {
            c.workers <= 2
        } else {
            mode != Mode::Diagnostic || [1, 7].contains(&c.workers)
        }
    });
    Ok(cases)
}

fn settings(source: &str, stage: Stage) -> Result<(usize, Vec<u64>)> {
    if stage == Stage::Smoke {
        let s: Smoke = toml::from_str(source)?;
        ensure!(
            s.design_version == 1
                && s.version_bits == 64
                && s.writer_id_bits == 64
                && s.experiment == "controlled"
                && s.smoke
                && s.seed > 0
                && s.requests_per_worker <= 1024,
            "invalid smoke configuration"
        );
        return Ok((s.requests_per_worker, vec![s.seed]));
    }
    // Validate the complete fixed matrix against the executable so an edit
    // to the shipped TOML cannot silently change the meaning of protocol v1.
    let pilot: Vec<u64> = (101..=104).collect();
    let main: Vec<u64> = (1..=16).collect();
    let protocol = serde_json::json!({
        "design_version":1,"experiment":"controlled","workload":"batch",
        "backends":BACKENDS,"mutex":MUTEXES,"workers":[1,2,4,7],
        "modes":["throughput","latency","diagnostic"],"diagnostic_workers":[1,7],
        "requests_per_worker":100000,"pilot_seeds":pilot,"seeds":main,"order":"williams-16",
        "stm":{"max_attempts":[1,8],"version_bits":64,"writer_id_bits":64,"ordering":"seq_cst","backoff":"none",
            "cells":N,"read_cap":16,"write_cap":16,"budget_mode":"static","instruction_budget":BUDGET},
        "base":{"unique_cells":16,"iterations":0,"writes":[0,1,16],"overlap":"disjoint"},
        "overlap":{"workers":[2,4,7],"shared_request_percent":[50,100],"rw_writes":[1],"ww_writes":[1,16]},
        "length":{"writes":1,"iterations_at_16_cells":[0,64,512,4096,32768],
            "cells_at_0_iterations":[4,8,16],"optional_anchors_max":1,
            "anchors":[{"workers":1,"overlap":"disjoint","shared_request_percent":0},
                       {"workers":7,"overlap":"disjoint","shared_request_percent":0},
                       {"workers":7,"overlap":"ww","shared_request_percent":100}]},
        "long_compute":{"enabled":true,"unique_cells":16,"writes":1,"iterations":[0,64,512,4096,32768],
            "body":"verified_helper","helper":"mix","instruction_budget":"max_k"}
    });
    ensure!(
        toml::from_str::<serde_json::Value>(source)? == protocol,
        "unsupported controlled protocol; use evaluation/main.toml"
    );
    Ok((100000, if stage == Stage::Main { main } else { pilot }))
}

pub(super) const DEFAULT_LATENCY_BYTES: u64 = 128 << 10;

impl Group {
    fn requests(&self) -> u64 {
        (self.q * self.condition.workers) as u64
    }

    pub(super) fn compressed_limit(&self) -> u64 {
        if self.mode == Mode::Latency {
            self.latency_row_bytes
        } else {
            16 << 10
        }
    }

    // Even if every sample has a distinct timestamp, it must be decodable.
    pub(super) fn row_limit(&self) -> u64 {
        65536
            + if self.mode == Mode::Latency {
                self.requests() * 48
            } else {
                0
            }
    }

    pub(super) fn anomaly_limit(&self) -> u64 {
        // Each input contains 16 indices <= 1023 and two u16-range values.
        // Allow for a full response, including the diagnostic counters.
        let per = if self.mode == Mode::Diagnostic {
            1024
        } else {
            512
        };
        frame_space(65536 + self.requests() * per)
    }

    pub(super) fn group_limit(&self) -> u64 {
        16 * self.compressed_limit() + 19 * FILE_OVERHEAD + self.anomaly_limit()
    }
}

struct Matrix {
    groups: Vec<Group>,
    overlaps: Vec<OverlapReport>,
    budget: Estimate,
    peak: u64,
}

// Resolve the exact job matrix without inspecting this host or hashing the
// generated requests. Only real plans go on to generate the input digests.
fn matrix(
    source: &str,
    stage: Stage,
    mode: Mode,
    calibration: Option<&Calibration>,
    latency_row_bytes: u64,
) -> Result<Matrix> {
    ensure!(
        (1..=1 << 32).contains(&latency_row_bytes)
            && (mode == Mode::Latency || latency_row_bytes == DEFAULT_LATENCY_BYTES),
        "invalid latency row budget"
    );
    let (initial, seeds) = settings(source, stage)?;
    let calibrated = matches!(stage, Stage::Length | Stage::Main);
    ensure!(
        calibration.is_some() == calibrated,
        "length and main stages require calibration"
    );
    let mut counts = BTreeMap::new();
    let anchor = calibration.and_then(|a| a.anchor);
    let cases = conditions(stage, mode, anchor)?;
    if let Some(cal) = calibration {
        ensure!(cal.version_bits == 64, "wrong calibration version width");
        ensure!(
            cal.writer_id_bits == 64,
            "wrong calibration writer ID width"
        );
        let allowed = conditions(Stage::Main, Mode::Throughput, anchor)?;
        for &(c, q) in &cal.counts {
            ensure!(
                allowed.contains(&c) && counts.insert(c, q).is_none(),
                "invalid or duplicate calibration"
            );
            check_q(c, q)?;
        }
        let required = if stage == Stage::Length {
            Stage::Pilot
        } else {
            Stage::Main
        };
        ensure!(
            conditions(required, Mode::Throughput, anchor)?
                .iter()
                .all(|c| counts.contains_key(c)),
            "incomplete calibration"
        );
    }
    let mut q_for = BTreeMap::new();
    let mut overlaps = Vec::new();
    let mut bytes = 0u64;
    let mut peak = 0u64;
    let mut anomaly = 0u64;
    let mut ids = crate::writer::Budget::default();
    let jobs_per_seed = jobs(1);

    for &c in &cases {
        let q = if stage == Stage::Main {
            counts[&c]
        } else {
            initial
        };
        check_q(c, q)?;
        q_for.insert(c, q);
        overlaps.push(overlap(c, q)?);

        let requests = (c.workers * q) as u64;
        let per = measure::record_bytes(mode) as u64;
        // Include the input, results, temporary exact histogram, worker
        // stacks and a process allowance. Check actual mappings at run time.
        peak = peak.max(
            (64 + 8 * c.workers as u64) * 1024 * 1024
                + requests * (per + size_of::<Request>() as u64 + 192),
        );
        let row = 65536
            + if mode == Mode::Latency {
                requests * 48
            } else {
                0
            };
        bytes += row * 16 * seeds.len() as u64;
        anomaly = anomaly.max(requests * (1024 + per * 8));
        // One fresh scratch per worker in both the warmup and timed
        // phases of each job, including diagnostics and resumed groups.
        for job in &jobs_per_seed {
            if let Some(bits) = job.writer_id_bits {
                ids.add(bits, &[c.workers as u64, 2, seeds.len() as u64])?;
            }
        }
    }

    let mut budget = Estimate::new();
    let mut groups = vec![];
    for seed in seeds {
        let mut order = cases.clone();
        shuffle(&mut order, SplitMix64(seed ^ 0x4000_0000_0000_0000));
        for condition in order {
            let group = Group {
                condition,
                mode,
                seed,
                q: q_for[&condition],
                jobs: jobs(seed),
                latency_row_bytes,
                input_hash: String::new(),
            };
            // An oversized normal row or a measurement anomaly stops the run.
            // The anomaly allowance is larger than one expanded normal row.
            budget.group(
                16,
                group.compressed_limit(),
                0,
                group.anomaly_limit() + FILE_OVERHEAD,
                group.row_limit(),
            )?;
            groups.push(group);
        }
    }
    Ok(Matrix {
        groups,
        overlaps,
        budget: budget.finish(bytes * 2 + anomaly + 16 * 1024 * 1024)?,
        peak,
    })
}

pub(super) fn estimate(
    source: &str,
    stage: Stage,
    mode: Mode,
    calibration: Option<Calibration>,
    latency_row_bytes: u64,
) -> Result<()> {
    // Before calibration use the widest possible matrix at the pilot count.
    // This example is never accepted as a calibration file by plan.
    let example = calibration.is_none() && matches!(stage, Stage::Length | Stage::Main);
    let calibration = if example {
        let anchor = Some(Condition {
            workers: 7,
            u: 16,
            w: 1,
            iterations: 0,
            overlap: Overlap::Rw,
            percent: 50,
        });
        let q = settings(source, stage)?.0;
        Some(Calibration {
            version_bits: 64,
            counts: conditions(Stage::Main, Mode::Throughput, anchor)?
                .into_iter()
                .map(|c| (c, q))
                .collect(),
            anchor,
            writer_id_bits: 64,
        })
    } else {
        calibration
    };
    let Matrix { budget, peak, .. } =
        matrix(source, stage, mode, calibration.as_ref(), latency_row_bytes)?;
    println!(
        "{}",
        serde_json::json!({"stage":stage,"mode":mode,"uncalibrated_example":example,
        "latency_row_bytes":latency_row_bytes,"max_memory":peak,"budget":budget})
    );
    Ok(())
}

impl Plan {
    pub fn anchor(&self) -> Option<Option<Condition>> {
        self.calibration.as_ref().map(|c| c.anchor)
    }
    pub fn new(
        source: String,
        stage: Stage,
        mode: Mode,
        calibration: Option<Calibration>,
        placement: Option<Placement>,
        limit: u64,
        latency_row_bytes: u64,
    ) -> Result<Self> {
        mode.check_build()?;
        settings(&source, stage)?;
        let env = Environment::inspect(placement, if stage == Stage::Smoke { 2 } else { 7 })?;
        let binary = crate::metadata::binary_sha256()?;
        let mut plan = Self {
            schema: "controlled-v3".into(),
            source,
            stage,
            mode,
            calibration,
            env,
            g05: Audit::current(&binary)?,
            binary,
            build: include_str!(concat!(env!("OUT_DIR"), "/build.txt")).into(),
            generator: GENERATOR.into(),
            compiler: env!("GENERATOR_REVISION").into(),
            mutex_source: env!("CONTROLLED_SOURCE").into(),
            programs: programs(),
            groups: vec![],
            overlaps: vec![],
            max_memory: 0,
            storage_bytes: 0,
            latency_row_bytes,
            limit,
        };
        plan.resolve()?;
        Ok(plan)
    }

    fn resolve(&mut self) -> Result<()> {
        ensure!(
            self.schema == "controlled-v3"
                && self.generator == GENERATOR
                && self.programs == programs()
                && self.compiler == env!("GENERATOR_REVISION")
                && self.mutex_source == env!("CONTROLLED_SOURCE"),
            "implementation mismatch"
        );
        ensure!(
            self.programs.values().map(|p| p.1).max() == Some(BUDGET),
            "wrong common instruction budget"
        );
        self.env.check(self.stage != Stage::Smoke)?;
        ensure!(
            self.env.line_bytes == 64
                && self.env.cpus.len() == if self.stage == Stage::Smoke { 2 } else { 7 },
            "expected 64-byte lines and required CPUs"
        );
        if let Some(receipt) = &self.g05 {
            receipt.check(&self.binary)?;
        }
        let Matrix {
            mut groups,
            overlaps,
            budget,
            peak,
        } = matrix(
            &self.source,
            self.stage,
            self.mode,
            self.calibration.as_ref(),
            self.latency_row_bytes,
        )?;
        self.storage_bytes = budget.storage_bytes;
        self.max_memory = peak;
        ensure!(
            self.storage_bytes <= self.limit,
            "estimated {} bytes exceed storage limit {}",
            self.storage_bytes,
            self.limit
        );
        measure::check_memory(peak)?;
        self.overlaps = overlaps;
        for g in &mut groups {
            g.input_hash =
                digest_inputs(g.condition, g.q, |i| stream(g.condition, i, g.seed, g.q))?;
        }
        self.groups = groups;
        Ok(())
    }

    pub fn verify(&mut self) -> Result<()> {
        let old = hash(self)?;
        self.resolve()?;
        ensure!(hash(self)? == old, "resolved schedule mismatch");
        Ok(())
    }

    pub fn preflight(&mut self) -> Result<()> {
        self.mode.check_build()?;
        if self.stage != Stage::Smoke {
            let (limit, _) =
                nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_MEMLOCK)?;
            let largest = self
                .groups
                .iter()
                .map(|g| g.condition.workers * g.q)
                .max()
                .context("empty schedule")? as u64;
            ensure!(
                largest * (size_of::<Request>() + measure::record_bytes(self.mode)) as u64 <= limit,
                "inputs and results exceed RLIMIT_MEMLOCK"
            );
        }
        ensure!(
            self.binary == crate::metadata::binary_sha256()?
                && self.build == include_str!(concat!(env!("OUT_DIR"), "/build.txt")),
            "wrong measurement binary"
        );
        ensure!(
            Audit::current(&self.binary)? == self.g05,
            "G05 receipt changed"
        );
        if self.stage != Stage::Smoke {
            self.g05
                .as_ref()
                .context("G05 approval required")?
                .verify_controlled()?;
            ensure!(
                fs::read_to_string("/sys/devices/system/cpu/smt/active")?.trim() == "0",
                "dedicated boot required"
            );
        }
        let mut current = self.env.clone();
        current.refresh()?;
        self.env.pin_control()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capacity_tracks_compressed_rows_and_separate_failure_reserve() -> Result<()> {
        let plan = |limit| matrix(MAIN, Stage::Pilot, Mode::Latency, None, limit);
        let m = plan(DEFAULT_LATENCY_BYTES)?;
        assert_eq!(m.budget.rows, 1920);
        assert_eq!(m.budget.v2_storage_bytes, 74_847_635_456);
        assert!(m.budget.storage_bytes < m.budget.v2_storage_bytes);
        assert!(
            m.groups
                .iter()
                .all(|g| g.group_limit() <= m.budget.recovery_bytes)
        );
        let larger = plan(DEFAULT_LATENCY_BYTES + 1)?;
        assert_eq!(
            larger.budget.storage_bytes,
            m.budget.storage_bytes + 2 * 1920
        );
        assert_eq!(larger.budget.max_expanded_row_bytes, 65536 + 48 * 700_000);
        assert_eq!(larger.budget.failure_bytes, m.budget.failure_bytes);
        assert!(plan(0).is_err() && plan(u64::MAX).is_err());
        assert!(
            matrix(
                MAIN,
                Stage::Main,
                Mode::Latency,
                None,
                DEFAULT_LATENCY_BYTES
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn calibration_binds_both_widths() -> Result<()> {
        let calibration = Calibration {
            version_bits: 64,
            writer_id_bits: 64,
            counts: conditions(Stage::Main, Mode::Throughput, None)?
                .into_iter()
                .map(|c| (c, 2))
                .collect(),
            anchor: None,
        };
        let plan = |cal: &Calibration| {
            matrix(
                MAIN,
                Stage::Main,
                Mode::Throughput,
                Some(cal),
                DEFAULT_LATENCY_BYTES,
            )
        };
        plan(&calibration)?;
        for key in ["version_bits", "writer_id_bits"] {
            let mut changed = serde_json::to_value(&calibration)?;
            changed[key] = serde_json::json!(32);
            let wrong: Calibration = serde_json::from_value(changed.clone())?;
            assert!(plan(&wrong).is_err());
            changed.as_object_mut().unwrap().remove(key);
            assert!(serde_json::from_value::<Calibration>(changed).is_err());
        }
        Ok(())
    }

    #[test]
    fn protocol_and_stream_replay() -> Result<()> {
        assert_eq!(
            settings(MAIN, Stage::Pilot)?,
            (100000, vec![101, 102, 103, 104])
        );
        assert_eq!(settings(MAIN, Stage::Main)?.1.len(), 16);
        assert!(settings(&MAIN.replace("98344", "98343"), Stage::Main).is_err());
        assert!(settings(&MAIN.replace("seq_cst", "relaxed"), Stage::Pilot).is_err());
        for (cfg, stage) in [
            (MAIN, Stage::Pilot),
            (
                include_str!("../../../../bench/evaluation/smoke.toml"),
                Stage::Smoke,
            ),
        ] {
            settings(cfg, stage)?;
            for key in ["version_bits", "writer_id_bits"] {
                let field = format!("{key} = 64");
                assert!(settings(&cfg.replace(&field, ""), stage).is_err());
                assert!(settings(&cfg.replace(&field, &format!("{key} = 32")), stage).is_err());
            }
        }
        let extra = Condition {
            workers: 7,
            overlap: Overlap::Rw,
            u: 16,
            w: 1,
            iterations: 0,
            percent: 50,
        };
        let cases = conditions(Stage::Main, Mode::Throughput, Some(extra))?;
        assert_eq!(cases.len(), 54);
        assert_eq!(
            conditions(Stage::Main, Mode::Diagnostic, Some(extra))?.len(),
            36
        );
        for c in cases {
            let data = generate(c, 101, 16)?;
            assert_eq!(
                input_hash(c, &data)?,
                digest_inputs(c, 16, |i| stream(c, i, 101, 16))?
            );
            for (i, input) in data.iter().enumerate() {
                let actual = input
                    .iter()
                    .filter(|r| r.ids != pattern(c, i, false))
                    .count();
                assert_eq!(actual, 16 * c.percent / 100);
            }
        }
        Ok(())
    }

    #[test]
    fn matrix_and_order() {
        let mut pairs = BTreeSet::new();
        for seed in 1..=16 {
            let order = jobs(seed);
            assert_eq!(order.iter().collect::<BTreeSet<_>>().len(), 16);
            for pair in order.windows(2) {
                assert!(pairs.insert(pair.to_owned()));
            }
        }
        assert_eq!(pairs.len(), 240);
        for (mode, n) in [(Mode::Throughput, 48), (Mode::Diagnostic, 30)] {
            let cases = conditions(Stage::Main, mode, None).unwrap();
            assert_eq!(cases.iter().collect::<BTreeSet<_>>().len(), n);
        }
        assert_eq!(programs().len(), 9);
        assert_eq!(programs().values().map(|p| p.1).max(), Some(BUDGET));
    }
    #[test]
    fn actual_input_overlaps() -> Result<()> {
        for c in conditions(Stage::Smoke, Mode::Throughput, None)? {
            let data = generate(c, 101, 10)?;
            let r = overlap(c, 10)?;
            let mut cells = [0; 4];
            let mut pairs = [0; 4];
            for worker in &data {
                for req in worker {
                    assert_eq!(
                        req.ids[..c.u]
                            .iter()
                            .copied()
                            .collect::<BTreeSet<_>>()
                            .len(),
                        c.u
                    );
                    assert!(req.ids.iter().all(|&i| i < N));
                }
            }
            if c.workers == 2 {
                for a in &data[0] {
                    for b in &data[1] {
                        let mut found = [false; 4];
                        for i in 0..c.u {
                            for j in 0..c.u {
                                if a.ids[i] == b.ids[j] {
                                    let k =
                                        if i < c.w { 0 } else { 2 } + if j < c.w { 0 } else { 1 };
                                    cells[k] += 1;
                                    found[k] = true;
                                }
                            }
                        }
                        for i in 0..4 {
                            pairs[i] += u64::from(found[i]);
                        }
                    }
                }
            }
            assert_eq!((r.cells, r.nonempty), (cells, pairs));
            assert_eq!(check_q(c, 3).is_err(), c.percent == 50);
            assert!(check_q(c, usize::MAX).is_err());
            assert_ne!(
                input_hash(c, &data)?,
                input_hash(c, &generate(c, 102, 10)?)?
            );
        }
        Ok(())
    }
}
