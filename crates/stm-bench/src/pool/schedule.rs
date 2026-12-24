//! Freeze logical input, treatment order and binary identities before execution.
use super::*;
use crate::archive_budget::{Estimate, FILE_OVERHEAD, frame_space};
use crate::input::backend;
use crate::input::{SplitMix64, check_counter_bound};

const CONFIG: &str = include_str!("../../../../bench/evaluation/pool.toml");
pub(super) const BACKENDS: [&str; 8] = [
    "global-try",
    backend::TL2,
    backend::NOREC,
    backend::DCTL,
    backend::DCOTL,
    backend::TWO_PLSF,
    backend::MULTIVERSE,
    backend::SS_STM,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum BackendSet {
    Legacy,
    SsStm,
    All,
}

impl BackendSet {
    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "legacy" => Ok(Self::Legacy),
            "ss-stm" => Ok(Self::SsStm),
            "all" => Ok(Self::All),
            _ => bail!("expected legacy, ss-stm or all"),
        }
    }

    pub(crate) fn names(self) -> &'static [&'static str] {
        match self {
            Self::Legacy => &BACKENDS[..7],
            Self::SsStm => &BACKENDS[7..],
            Self::All => &BACKENDS,
        }
    }

    pub(crate) fn order(self, index: usize) -> Vec<&'static str> {
        let mut names = self.names().to_vec();
        names.rotate_left((index % 5) % self.names().len());
        if index >= 5 {
            names.reverse();
        }
        names
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Stage {
    Smoke,
    Pilot,
    Main,
    Detail,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub backends: BackendSet,
    pub version_bits: u32,
    #[serde(default = "crate::writer::missing")]
    pub writer_id_bits: Option<u32>,
    pub backend: String,
    pub condition: Condition,
    pub reasons: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub backends: BackendSet,
    schema: String,
    source: String,
    pub stage: Stage,
    pub mode: Mode,
    pub env: Environment,
    pub binary: String,
    pub build: String,
    revision: String,
    compiler: String,
    g05: Option<Audit>,
    programs: BTreeMap<Policy, Value>,
    pub selection: Option<Vec<Selection>>,
    pub groups: Vec<Group>,
    pub storage_bytes: u64,
    limit: u64,
}

pub(super) fn generate(c: &Condition, seed: u64) -> Inputs {
    let mut id = 1000;
    if c.kind != Kind::Steady {
        return vec![(0..c.samples as u32).map(|i| Op::Push(id + i)).collect()];
    }
    c.requests
        .iter()
        .enumerate()
        .map(|(worker, &n)| {
            let mut rng = SplitMix64(seed ^ ((worker as u64) << 32));
            let mut stream = Vec::with_capacity(n);
            for i in 0..n / 2 {
                let push = Op::Push(id);
                id += 1;
                stream.extend(if (worker == 0 && i == 0) || rng.below(2) == 0 {
                    [push, Op::Pop]
                } else {
                    [Op::Pop, push]
                });
            }
            stream
        })
        .collect()
}

fn cases(smoke: bool, workers: usize) -> Vec<Condition> {
    let mut out = Vec::new();
    let unit = if smoke { 4 } else { 1024 };
    let mut skew = vec![unit; workers];
    skew[0] = unit * (workers + 1);
    let profiles = [vec![2 * unit * workers], vec![2 * unit; workers], skew];
    for initial_free in [128, 4] {
        for requests in &profiles {
            out.push(Condition {
                kind: Kind::Steady,
                initial_free,
                requests: requests.clone(),
                readers: 0,
                samples: 0,
                attempts: 1,
            });
        }
    }
    for (kind, initial_free) in [(Kind::Grow, 0), (Kind::Trim, 64)] {
        for readers in [0, workers - 1] {
            out.push(Condition {
                kind,
                initial_free,
                requests: vec![],
                readers,
                samples: if smoke { 2 } else { 64 },
                attempts: 1,
            });
        }
    }
    out
}

fn order<T: Copy, const N: usize>(mut items: [T; N], index: usize) -> [T; N] {
    items.rotate_left(index % 5);
    if index >= 5 {
        items.reverse();
    }
    items
}

// Each process runs at most one plan, including on resume. A diagnostic
// wrapper owns one underlying scratch. Offline verification constructs none.
fn count_ids(ids: &mut crate::writer::Budget, bits: u32, c: &Condition) -> Result<()> {
    let policies = POLICIES.len() as u64;
    if c.kind == Kind::Steady {
        // Setup, snapshot and one context per worker, twice with warmup.
        let contexts = (c.requests.len() as u64)
            .checked_add(2)
            .context("too many workers")?;
        return ids.add(bits, &[policies, 2, contexts]);
    }
    // Every warmup/sample builds a store, takes a snapshot and creates
    // both grow and trim managers. Grow also runs a user request. Trim
    // needs a second snapshot and a preparatory user and grow manager.
    let fixed = if c.kind == Kind::Grow { 5 } else { 7 };
    let contexts = (c.readers as u64)
        .checked_add(fixed)
        .context("too many readers")?;
    let samples = (c.samples as u64)
        .checked_add(1)
        .context("too many samples")?;
    ids.add(bits, &[policies, samples, contexts])
}

fn groups(
    backends: BackendSet,
    stage: Stage,
    mode: Mode,
    workers: usize,
    selection: Option<&[Selection]>,
) -> Result<Vec<Group>> {
    matrix(backends, stage, mode, workers, selection, true)
}

fn matrix(
    backends: BackendSet,
    stage: Stage,
    mode: Mode,
    workers: usize,
    selection: Option<&[Selection]>,
    hash_inputs: bool,
) -> Result<Vec<Group>> {
    ensure!(
        (stage == Stage::Detail) == selection.is_some(),
        "only detail requires --selection"
    );
    let mut cases = cases(stage == Stage::Smoke, workers);
    let mut selected = BTreeSet::new();
    for s in selection.into_iter().flatten() {
        let mut base = s.condition.clone();
        base.attempts = 1;
        ensure!(
            s.backends == backends
                && s.version_bits == 64
                && backends.names().contains(&s.backend.as_str())
                && s.writer_id_bits == crate::writer::bits(&s.backend, s.version_bits)
                && cases.contains(&base)
                && matches!(s.condition.attempts, 1 | 8)
                && !s.reasons.is_empty()
                && selected.insert((s.backend.as_str(), s.condition.clone())),
            "invalid detail selection"
        );
    }
    if mode == Mode::Throughput {
        cases.retain(|c| c.kind == Kind::Steady);
    }
    let seeds = match stage {
        Stage::Smoke => 101..=101,
        Stage::Pilot => 101..=102,
        Stage::Main => 1..=10,
        Stage::Detail => 201..=210,
    };
    let mut groups = Vec::new();
    let mut ids = crate::writer::Budget::default();
    for (index, seed) in seeds.enumerate() {
        for case in &cases {
            let mut c = case.clone();
            if stage == Stage::Detail {
                c.requests.iter_mut().for_each(|n| *n *= 8);
                c.samples *= 8;
            }
            let input_hash = if hash_inputs {
                hash(&(
                    c.kind,
                    c.initial_free,
                    &c.requests,
                    c.readers,
                    generate(&c, seed),
                ))?
            } else {
                String::new()
            };
            for backend in backends.order(index) {
                for attempts in if index < 5 { [1, 8] } else { [8, 1] } {
                    let mut base = case.clone();
                    base.attempts = attempts;
                    if stage == Stage::Detail && !selected.contains(&(backend, base)) {
                        continue;
                    }
                    c.attempts = attempts;
                    let count = 512
                        + c.requests.iter().sum::<usize>() as u64
                        + c.readers as u64 * 1_000_000;
                    check_counter_bound(backend, 64, count, count * 8)?;
                    let writer_id_bits = crate::writer::bits(backend, 64);
                    if let Some(bits) = writer_id_bits {
                        count_ids(&mut ids, bits, &c)?;
                    }
                    groups.push(Group {
                        writer_id_bits,
                        condition: c.clone(),
                        mode,
                        seed,
                        backend: backend.into(),
                        policies: order(POLICIES, index),
                        input_hash: input_hash.clone(),
                    });
                }
            }
        }
    }
    ensure!(!groups.is_empty(), "no selected conditions for this mode");
    Ok(groups)
}

impl Group {
    pub(super) fn compact_limit(&self) -> u64 {
        32 << 10
    }

    fn temporary(&self) -> u64 {
        5 * (self.compressed_limit() + FILE_OVERHEAD)
    }

    fn overflow(&self) -> u64 {
        // One raw row can exceed the compression allowance. Preserve it,
        // but stop before another one is created.
        frame_space(self.row_limit()).saturating_sub(self.compressed_limit())
    }

    pub(super) fn group_limit(&self) -> u64 {
        5 * self.compact_limit() + 7 * FILE_OVERHEAD + self.temporary() + self.overflow()
    }

    // Budget the compressed representation independently of the decoder cap.
    // Pilot runs must confirm these allowances before using the same protocol.
    pub(super) fn compressed_limit(&self) -> u64 {
        let c = &self.condition;
        let record = match self.mode {
            Mode::Diagnostic => 128 + 64 * u64::from(c.attempts),
            Mode::Latency => 64,
            Mode::Throughput => 32,
        };
        65536 + c.requests.iter().sum::<usize>() as u64 * record + c.samples as u64 * 16384
    }

    // Uncompressed row ceiling, including inputs, terminal images and metadata.
    pub(super) fn row_limit(&self) -> u64 {
        let c = &self.condition;
        let record = if self.mode == Mode::Diagnostic {
            256 + 2048 * u64::from(c.attempts)
        } else {
            256
        };
        65536 + c.requests.iter().sum::<usize>() as u64 * record + c.samples as u64 * 131072
    }
}

fn validate(source: &str) -> Result<()> {
    // v1 fixes all axes. Reject even plausible edits to avoid mixing protocols.
    let source = toml::from_str::<toml::Value>(source)?;
    ensure!(
        source == toml::from_str::<toml::Value>(CONFIG)?
            && source["version_bits"].as_integer() == Some(64)
            && source["writer_id_bits"].as_integer() == Some(64),
        "expected pool protocol v1"
    );

    Ok(())
}

fn budget(groups: &[Group]) -> Result<Estimate> {
    let mut budget = Estimate::new();
    let mut old = 64 << 20;
    for g in groups {
        budget.group(
            5,
            g.compact_limit(),
            g.temporary(),
            g.overflow(),
            g.row_limit(),
        )?;
        old += 10 * (g.compressed_limit() + 8192);
    }
    budget.finish(old)
}

fn all_selections(backends: BackendSet) -> Vec<Selection> {
    let mut selections = Vec::new();
    for &backend in backends.names() {
        for mut condition in cases(false, 7) {
            for attempts in [1, 8] {
                condition.attempts = attempts;
                selections.push(Selection {
                    backends,
                    version_bits: 64,
                    backend: backend.into(),
                    writer_id_bits: crate::writer::bits(backend, 64),
                    condition: condition.clone(),
                    reasons: vec!["capacity estimate only".into()],
                });
            }
        }
    }
    selections
}

pub(super) fn estimate(
    backends: BackendSet,
    source: &str,
    stage: Stage,
    mode: Mode,
    workers: usize,
    selection: Option<Vec<Selection>>,
) -> Result<()> {
    validate(source)?;
    let all = stage == Stage::Detail && selection.is_none();
    let selection = if all {
        Some(all_selections(backends))
    } else {
        selection
    };
    let groups = matrix(backends, stage, mode, workers, selection.as_deref(), false)?;
    println!(
        "{}",
        serde_json::json!({"backends":backends,"stage":stage,"mode":mode,"all_selected_example":all,
        "budget":budget(&groups)?})
    );
    Ok(())
}

fn programs() -> BTreeMap<Policy, Value> {
    POLICIES
        .into_iter()
        .map(|p| (p, engine::metadata(p)))
        .collect()
}

impl Plan {
    pub(super) fn new(
        backends: BackendSet,
        source: String,
        stage: Stage,
        mode: Mode,
        env: Environment,
        selection: Option<Vec<Selection>>,
        limit: u64,
    ) -> Result<Self> {
        let binary = crate::metadata::binary_sha256()?;
        let mut p = Self {
            backends,
            schema: "pool-v4".into(),
            source,
            stage,
            mode,
            env,
            g05: Audit::current(&binary)?,
            binary,
            build: include_str!(concat!(env!("OUT_DIR"), "/build.txt")).into(),
            revision: env!("POOL_SOURCE").into(),
            compiler: env!("GENERATOR_REVISION").into(),
            programs: programs(),
            selection,
            groups: vec![],
            storage_bytes: 0,
            limit,
        };
        p.resolve()?;
        Ok(p)
    }
    pub(super) fn resolve(&mut self) -> Result<()> {
        validate(&self.source)?;
        ensure!(
            self.schema == "pool-v4"
                && self.programs == programs()
                && self.compiler == env!("GENERATOR_REVISION")
                && self.revision == env!("POOL_SOURCE"),
            "implementation mismatch"
        );
        self.env.check(self.stage != Stage::Smoke)?;
        ensure!(
            self.env.line_bytes == 64
                && (self.env.cpus.len() == 7
                    || (self.stage == Stage::Smoke && self.env.cpus.len() == 2)),
            "wrong worker count or cache line"
        );
        if let Some(audit) = &self.g05 {
            audit.check(&self.binary)?;
        }
        self.groups = groups(
            self.backends,
            self.stage,
            self.mode,
            self.env.cpus.len(),
            self.selection.as_deref(),
        )?;
        self.storage_bytes = budget(&self.groups)?.storage_bytes;
        ensure!(
            self.storage_bytes <= self.limit,
            "estimated {} bytes exceed limit {}",
            self.storage_bytes,
            self.limit
        );
        Ok(())
    }
    pub(super) fn preflight(&self) -> Result<()> {
        self.mode.check_build()?;
        ensure!(
            self.binary == crate::metadata::binary_sha256()?
                && self.build == include_str!(concat!(env!("OUT_DIR"), "/build.txt")),
            "wrong measurement binary"
        );
        ensure!(
            Audit::current(&self.binary)? == self.g05,
            "G05 approval changed"
        );
        if self.stage != Stage::Smoke {
            self.g05
                .as_ref()
                .context("G05 approval required")?
                .verify_pool()?;
            ensure!(
                fs::read_to_string("/sys/devices/system/cpu/smt/active")?.trim() == "0",
                "dedicated boot required"
            );
        }
        self.env.clone().refresh()?;
        self.env.pin_control()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preflight_counts_every_warmup_manager_reader_and_policy() -> Result<()> {
        for c in cases(true, 2) {
            let count = match c.kind {
                Kind::Steady => 10 * (2 + c.requests.len() as u64),
                Kind::Grow => 15 * (5 + c.readers as u64),
                Kind::Trim => 15 * (7 + c.readers as u64),
            };
            let mut ids = crate::writer::Budget::default();
            ids.add(64, &[u64::MAX - 1 - count])?;
            count_ids(&mut ids, 64, &c)?;
            assert!(ids.add(64, &[1]).is_err());
        }
        Ok(())
    }

    #[test]
    fn reserve_one_temporary_group_per_run_and_recovery() -> Result<()> {
        let all = all_selections(BackendSet::Legacy);
        let groups = matrix(
            BackendSet::Legacy,
            Stage::Detail,
            Mode::Diagnostic,
            7,
            Some(&all),
            false,
        )?;
        let b = budget(&groups)?;
        assert_eq!(b.rows, 7000);
        assert_eq!(b.storage_bytes, b.recovery_bytes * 2);
        assert_eq!(
            b.temporary_bytes,
            groups.iter().map(Group::temporary).max().unwrap()
        );
        assert!(b.storage_bytes < b.v2_storage_bytes);
        assert!(groups.iter().all(|g| g.group_limit() <= b.recovery_bytes));
        let subset = matrix(
            BackendSet::Legacy,
            Stage::Detail,
            Mode::Diagnostic,
            7,
            Some(&all[..1]),
            false,
        )?;
        assert_eq!(budget(&subset)?.rows, 50);
        assert!(budget(&subset)?.storage_bytes < b.storage_bytes);
        Ok(())
    }

    #[test]
    fn exact_matrix_and_order() -> Result<()> {
        validate(CONFIG)?;
        for key in ["version_bits", "writer_id_bits"] {
            assert!(
                validate(&CONFIG.replace(&format!("{key} = 64"), &format!("{key} = 32"))).is_err()
            );
        }
        let mut counts = [0; 2];
        for mode in [Mode::Throughput, Mode::Latency, Mode::Diagnostic] {
            let plan = groups(BackendSet::Legacy, Stage::Main, mode, 7, None)?;
            let mut unique = BTreeSet::new();
            for g in &plan {
                counts[usize::from(g.condition.kind != Kind::Steady)] += 5;
                ensure!(
                    unique.insert((&g.backend, &g.condition, g.seed)),
                    "duplicate group"
                );
                assert_eq!(g.policies.into_iter().collect::<BTreeSet<_>>().len(), 5);
            }
            assert_eq!(plan[0].policies, POLICIES);
            assert_eq!(plan[plan.len() / 2].policies, order(POLICIES, 5));
            assert_eq!(plan[plan.len() / 2].condition.attempts, 8);
            assert_eq!(plan[plan.len() / 2].backend, BACKENDS[6]);
        }
        assert_eq!(counts, [12600, 5600]);
        Ok(())
    }

    #[test]
    fn extended_matrix_uses_the_selected_backends_in_every_mode() -> Result<()> {
        for (set, count) in [
            (BackendSet::Legacy, 7),
            (BackendSet::SsStm, 1),
            (BackendSet::All, 8),
        ] {
            let selection = all_selections(set);
            assert_eq!(selection.len(), 20 * count);
            for mode in [Mode::Throughput, Mode::Latency, Mode::Diagnostic] {
                let rows = if mode == Mode::Throughput { 60 } else { 100 };
                for (stage, seeds) in [
                    (Stage::Smoke, 1),
                    (Stage::Pilot, 2),
                    (Stage::Main, 10),
                    (Stage::Detail, 10),
                ] {
                    let detail = (stage == Stage::Detail).then_some(selection.as_slice());
                    let plan = matrix(set, stage, mode, 7, detail, false)?;
                    assert_eq!(plan.len() * 5, rows * seeds * count);
                    for &id in set.names() {
                        assert_eq!(
                            plan.iter().filter(|g| g.backend == id).count() * 5,
                            rows * seeds
                        );
                    }
                }
            }
            for index in 0..5 {
                assert!(
                    set.order(index)
                        .into_iter()
                        .eq(set.order(index + 5).into_iter().rev())
                );
            }
        }
        let choices = all_selections(BackendSet::SsStm);
        assert!(
            matrix(
                BackendSet::All,
                Stage::Detail,
                Mode::Latency,
                7,
                Some(&choices),
                false
            )
            .is_err()
        );
        assert!(BackendSet::parse("ss-stm-base").is_err());
        Ok(())
    }

    #[test]
    fn detail_requires_the_main_version_even_without_writer_ids() -> Result<()> {
        let set = BackendSet::SsStm;
        let mut selection = all_selections(set).pop().unwrap();
        assert_eq!(selection.writer_id_bits, None);
        let detail = |s: &Selection| {
            matrix(
                set,
                Stage::Detail,
                Mode::Latency,
                7,
                Some(std::slice::from_ref(s)),
                false,
            )
        };
        detail(&selection)?;
        selection.version_bits = 32;
        assert!(detail(&selection).is_err());
        let mut legacy = serde_json::to_value(&selection)?;
        legacy.as_object_mut().unwrap().remove("version_bits");
        assert!(serde_json::from_value::<Selection>(legacy).is_err());
        Ok(())
    }

    #[test]
    fn streams_and_detail_replay() -> Result<()> {
        let mut selection = vec![];
        for c in cases(false, 7) {
            let inputs = generate(&c, 1);
            if c.kind == Kind::Steady {
                let mut ids = BTreeSet::new();
                assert_eq!(inputs[0][0], Op::Push(1000));
                for pair in inputs.iter().flat_map(|stream| stream.as_chunks::<2>().0) {
                    match *pair {
                        [Op::Push(id), Op::Pop] | [Op::Pop, Op::Push(id)] => {
                            assert!(ids.insert(id))
                        }
                        _ => panic!("unbalanced stream"),
                    }
                }
                assert_eq!(ids.len(), 7168);
            }
            selection.push(Selection {
                backends: BackendSet::Legacy,
                version_bits: 64,
                backend: BACKENDS[0].into(),
                writer_id_bits: None,
                condition: c,
                reasons: vec!["p95".into()],
            });
        }
        let detail = groups(
            BackendSet::Legacy,
            Stage::Detail,
            Mode::Latency,
            7,
            Some(&selection),
        )?;
        assert_eq!(detail.len(), 100);
        assert_eq!(detail[0].condition.requests, [14336 * 8]);
        assert_eq!(detail.last().unwrap().condition.samples, 512);
        assert_eq!(detail.last().unwrap().seed, 210);
        selection.push(selection[0].clone());
        assert!(
            groups(
                BackendSet::Legacy,
                Stage::Detail,
                Mode::Latency,
                7,
                Some(&selection)
            )
            .is_err()
        );
        assert!(
            groups(
                BackendSet::Legacy,
                Stage::Main,
                Mode::Latency,
                7,
                Some(&selection)
            )
            .is_err()
        );
        Ok(())
    }
}
