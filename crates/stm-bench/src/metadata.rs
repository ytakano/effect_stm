use crate::{
    digest, hash,
    input::{Config, GENERATOR, Kind, Mode, Workload},
    measure::{Terminal, lookup},
    placement::{Environment, Placement},
    schedule::Schedule,
    stats::operations,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io::Read, path::Path};
use stm_workloads::{
    bank, bits, loops,
    measured::{nodes, ring},
};

pub(crate) mod audit;
use audit::{Audit, file_sha256};

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub binary_sha256: String,
    diagnostic: bool,
    version32: bool,
    version64: bool,
    conditions: String,
    pub generator_id: String,
    generator_revision: String,
    generator_settings: String,
    input_generator: String,
    transactions: BTreeMap<String, (u32, String, u32, u32)>,
}

pub(crate) fn binary_sha256() -> Result<String> {
    #[cfg(target_os = "linux")]
    let executable = Path::new("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let executable = &std::env::current_exe()?;
    file_sha256(executable)
}

impl Build {
    pub(crate) fn inspect() -> Result<Self> {
        let generator_revision = env!("GENERATOR_REVISION").to_owned();
        let generator_settings = String::from(
            "stm_module! shared AOT; verified container TIR; logical indices; inline helpers; unrolled loops; static and metered budgets; checked u32 arithmetic; linear logs; no external backoff",
        );
        let generator_id = hash(&(&generator_revision, &generator_settings))?;
        let binary_sha256 = binary_sha256()?;
        let conditions = include_str!(concat!(env!("OUT_DIR"), "/build.txt")).to_owned();
        macro_rules! transaction {
            ($module:ident, $name:ident) => {{
                use $module::$name::{K, PROGRAM_HASH, READ_BOUND, WRITE_BOUND};
                (
                    stringify!($name).to_owned(),
                    (K, format!("{PROGRAM_HASH:016x}"), READ_BOUND, WRITE_BOUND),
                )
            }};
        }
        let transactions = [
            transaction!(bank, read8),
            transaction!(bank, increment),
            transaction!(bank, transfer),
            transaction!(bits, bit_flip),
            transaction!(ring, enqueue),
            transaction!(ring, dequeue),
            transaction!(loops, sum8),
            transaction!(nodes, contains8),
            transaction!(nodes, swap_front),
        ]
        .into();
        Ok(Self {
            binary_sha256,
            diagnostic: cfg!(feature = "diagnostic"),
            version32: cfg!(feature = "version32"),
            version64: true,
            conditions,
            generator_id,
            generator_revision,
            generator_settings,
            input_generator: GENERATOR.into(),
            transactions,
        })
    }
}

#[test]
fn generator_revision_includes_nested_pool_codegen() {
    // Keep this inventory independent of the build script's directory walk.
    // Order is by crate, then by sorted path components within each crate.
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sources = Vec::new();
    for path in [
        "../stm-ir/src/containers/local.rs",
        "../stm-ir/src/containers/shared.rs",
        "../stm-ir/src/containers/verify.rs",
        "../stm-ir/src/containers.rs",
        "../stm-ir/src/hash.rs",
        "../stm-ir/src/lib.rs",
        "../stm-ir/src/pool.rs",
        "../stm-ir/src/repeat.rs",
        "../stm-ir/src/values.rs",
        "../stm-compiler/src/containers/control.rs",
        "../stm-compiler/src/containers/emit/dispatch.rs",
        "../stm-compiler/src/containers/emit/groups/nodes.rs",
        "../stm-compiler/src/containers/emit/groups/rows.rs",
        "../stm-compiler/src/containers/emit/groups/tests.rs",
        "../stm-compiler/src/containers/emit/groups.rs",
        "../stm-compiler/src/containers/emit/local.rs",
        "../stm-compiler/src/containers/emit/storage/client.rs",
        "../stm-compiler/src/containers/emit/storage.rs",
        "../stm-compiler/src/containers/emit.rs",
        "../stm-compiler/src/containers/local.rs",
        "../stm-compiler/src/containers/shared.rs",
        "../stm-compiler/src/containers.rs",
        "../stm-compiler/src/enums.rs",
        "../stm-compiler/src/generate/access.rs",
        "../stm-compiler/src/generate/dispatch.rs",
        "../stm-compiler/src/generate/layout.rs",
        "../stm-compiler/src/generate/pool.rs",
        "../stm-compiler/src/generate/repeat.rs",
        "../stm-compiler/src/generate/revisit.rs",
        "../stm-compiler/src/generate/segmented.rs",
        "../stm-compiler/src/generate.rs",
        "../stm-compiler/src/layout.rs",
        "../stm-compiler/src/lib.rs",
        "../stm-compiler/src/repeat.rs",
        "../stm-macros/src/lib.rs",
    ] {
        sources.extend_from_slice(path.as_bytes());
        sources.extend(fs::read(base.join(path)).unwrap());
    }
    assert_eq!(env!("GENERATOR_REVISION"), digest(sources));
}

const SCHEMA_VERSION: u32 = 8;

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct ExpectedTerminals {
    backend: String,
    workload: Workload,
    workers: usize,
    operation: Kind,
    allowed: Vec<Terminal>,
}

impl ExpectedTerminals {
    fn generate(cfg: &Config) -> Result<Vec<Self>> {
        let mut rows = Vec::new();
        for id in &cfg.backends {
            let backend = lookup(id, cfg.version_bits)?;
            for &workload in &cfg.workloads {
                for &workers in &cfg.workers {
                    // The aggregate "all" scope is not an input operation.
                    for &operation in operations(workload).iter().flatten() {
                        rows.push(Self {
                            backend: id.clone(),
                            workload,
                            workers,
                            operation,
                            allowed: backend.expected_terminals(
                                workload,
                                workers,
                                operation,
                                cfg.requests_per_worker,
                            ),
                        });
                    }
                }
            }
        }
        Ok(rows)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub budget: Option<crate::budget::Binding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<crate::recovery::History>,
    pub config: Config,
    pub source_sha256: String,
    pub mode: Mode,
    pub schedule: Schedule,
    expected_terminals: Vec<ExpectedTerminals>,
    pub environment: Environment,
    pub build: Build,
    pub environment_id: String,
    pub build_id: String,
    g05: Option<Audit>,
}

impl Manifest {
    const MAX_BYTES: u64 = 128 * 1024 * 1024;

    pub fn header_len(path: &Path, kind: &str) -> Result<u64> {
        let meta = path
            .symlink_metadata()
            .with_context(|| format!("checking {}", path.display()))?;
        ensure!(
            meta.is_file(),
            "{kind} must be a regular file: {}",
            path.display()
        );
        ensure!(meta.len() <= Self::MAX_BYTES, "{kind} too large");
        Ok(meta.len())
    }

    fn read_header(path: &Path, kind: &str) -> Result<Vec<u8>> {
        Self::header_len(path, kind)?;
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(Self::MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= Self::MAX_BYTES, "{kind} too large");
        Ok(bytes)
    }

    pub fn read_config(path: &Path) -> Result<String> {
        Ok(String::from_utf8(Self::read_header(
            path,
            "configuration",
        )?)?)
    }

    pub fn read(path: &Path) -> Result<(Self, Vec<u8>)> {
        let bytes = Self::read_header(path, "manifest")?;
        Ok((serde_json::from_slice(&bytes)?, bytes))
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec_pretty(self)?;
        ensure!(bytes.len() as u64 <= Self::MAX_BYTES, "manifest too large");
        Ok(bytes)
    }

    // Charge only the portion of the header not covered by the fixed costs.
    pub fn storage_estimate(&self, header: u64) -> Result<u64> {
        use crate::estimate::add;
        let fixed = self
            .schedule
            .estimates
            .iter()
            .try_fold(0, |n, e| add(n, e.fixed_bytes))?;
        let max_header = add(header, self.environment.frequency_growth())?;
        add(
            self.schedule.estimated_bytes,
            max_header.saturating_sub(fixed),
        )
    }

    pub fn new(source: &str, mode: Mode, placement: Option<Placement>) -> Result<Self> {
        Self::from_config(digest(source), toml::from_str(source)?, mode, placement)
    }

    pub(crate) fn from_config(
        source_sha256: String,
        source: Config,
        mode: Mode,
        placement: Option<Placement>,
    ) -> Result<Self> {
        mode.check_build()?;
        ensure!(
            !source.full || placement.is_some(),
            "full suite requires explicit control and worker CPUs"
        );
        let count = source.workers.iter().copied().max().unwrap_or_default();
        let environment = Environment::inspect(placement, count)?;
        Self::with_environment(source_sha256, source, mode, environment)
    }

    pub(crate) fn with_environment(
        source_sha256: String,
        source: Config,
        mode: Mode,
        environment: Environment,
    ) -> Result<Self> {
        let config = source.resolve(mode, environment.cpus.len())?;
        let build = Build::inspect()?;
        let g05 = Audit::current(&build.binary_sha256)?;
        let environment_id = hash(&environment)?;
        let build_id = hash(&(&build, &g05))?;
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            budget: None,
            resume: None,
            source_sha256,
            mode,
            schedule: Schedule::generate(&config)?,
            expected_terminals: ExpectedTerminals::generate(&config)?,
            config,
            environment,
            build,
            environment_id,
            build_id,
            g05,
        })
    }

    pub fn evidence(&self) -> Option<&std::path::Path> {
        self.g05.as_ref().map(|a| std::path::Path::new(&a.evidence))
    }

    pub fn audit_status(&self) -> &'static str {
        if self.g05.is_some() {
            "reviewed"
        } else {
            "unreviewed"
        }
    }

    pub fn refresh_for_run(&mut self, strict: bool) -> Result<()> {
        let strict = strict || self.config.full;
        ensure!(
            !strict || self.budget.is_some(),
            "preflight requires a --budget-root plan"
        );
        let current = Audit::current(&self.build.binary_sha256)
            .context("invalid G05 receipt, check approval and generate a new plan")?;
        ensure!(
            current == self.g05,
            "G05 receipt changed, generate a new plan"
        );
        if strict {
            self.g05
                .as_ref()
                .context("G05 approval required in manifest.json, approve and generate a new plan")?
                .verify_evidence(&self.build)
                .context("G05 preflight failed")?;
        }
        self.check_schedule(Schedule::generate(&self.config)?)?;
        self.environment.refresh()?;
        self.environment_id = hash(&self.environment)?;
        Ok(())
    }

    pub fn verify_metadata(&self, source: &str, build: Option<&Build>) -> Result<()> {
        ensure!(
            self.source_sha256 == digest(source),
            "changed configuration"
        );
        let source: Config = toml::from_str(source)?;
        self.mode.check_build()?;
        let resolved = source.resolve(self.mode, self.environment.cpus.len())?;
        ensure!(
            hash(&resolved)? == hash(&self.config)?,
            "changed configuration"
        );
        ensure!(
            self.expected_terminals == ExpectedTerminals::generate(&resolved)?,
            "changed expected terminal outcomes"
        );
        // A chain of resumes shares the process image. Hash it only once.
        let current;
        let expected = match build {
            Some(build) => build,
            None => {
                current = Build::inspect()?;
                &current
            }
        };
        ensure!(
            self.schema_version == SCHEMA_VERSION
                && &self.build == expected
                && self.build_id == hash(&(&self.build, &self.g05))?,
            "inconsistent build, binary SHA-256, generator or G05 audit"
        );
        if let Some(audit) = &self.g05 {
            audit.check(&self.build.binary_sha256)?;
        }
        self.environment.check(self.config.full)?;
        ensure!(
            self.environment_id == hash(&self.environment)?,
            "inconsistent environment"
        );
        Ok(())
    }

    pub fn check_schedule(&self, regenerated: Schedule) -> Result<()> {
        ensure!(
            self.schedule == regenerated,
            "changed schedule or planned inputs"
        );
        Ok(())
    }
}

#[test]
#[cfg(target_os = "linux")]
fn full_requires_approval_even_without_the_preflight_flag() -> Result<()> {
    // Only exercise the gate. Never generate or execute a full suite.
    let mut source = include_str!("../../../bench/smoke.toml")
        .replace("1000", "10")
        .replace("[1, 2]", "[1]");
    let mode = if cfg!(feature = "diagnostic") {
        source = source.replace("throughput", "diagnostic");
        Mode::Diagnostic
    } else {
        Mode::Throughput
    };
    let mut plan = Manifest::new(&source, mode, None)?;
    assert!(plan.g05.is_none());
    plan.config.full = true;
    let root = std::env::temp_dir().canonicalize()?;
    plan.budget = Some(crate::budget::Binding::new(
        &root,
        Some(&root.join("plan")),
        &plan,
    )?);
    let error = plan.refresh_for_run(false).unwrap_err();
    assert!(
        error.to_string().contains("G05 approval required"),
        "{error:#}"
    );
    Ok(())
}
