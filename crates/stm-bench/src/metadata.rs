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
use std::{collections::BTreeMap, fs};
use stm_workloads::{bank, bits, loops, nodes, ring};

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Audit {
    result: String,
    binary_sha256: String,
    evidence: String,
    hashes: BTreeMap<String, String>,
    review: String,
}

impl Audit {
    fn current(sha: &str) -> Result<Option<Self>> {
        let path = std::env::current_exe()?.with_file_name(format!("stm-bench.{sha}.g05.json"));
        if !path.try_exists()? {
            eprintln!("G05 not reviewed for this binary. Unreviewed binary.");
            return Ok(None);
        }
        let audit: Self = serde_json::from_slice(&fs::read(path)?)?;
        audit.check(sha)?;
        Ok(Some(audit))
    }

    fn check(&self, sha: &str) -> Result<()> {
        ensure!(
            self.result == "pass"
                && !self.review.trim().eq_ignore_ascii_case(sha)
                && self
                    .review
                    .split(|c: char| !c.is_ascii_hexdigit())
                    .any(|token| token.eq_ignore_ascii_case(sha))
                && !self.evidence.is_empty()
                && self.binary_sha256 == sha
                && self.hashes.get("stm-bench").is_some_and(|v| v == sha),
            "invalid G05 receipt"
        );
        for key in [
            "artifact.json",
            "expanded.rs",
            "link.map",
            "tree.txt",
            "disassembly.txt",
            "symbols.txt",
        ] {
            ensure!(
                self.hashes
                    .get(key)
                    .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())),
                "missing G05 evidence {key}"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub binary_sha256: String,
    diagnostic: bool,
    conditions: String,
    pub generator_id: String,
    generator_revision: String,
    generator_settings: String,
    input_generator: String,
    transactions: BTreeMap<String, (u32, String, u32, u32)>,
}

impl Build {
    fn inspect() -> Result<Self> {
        let generator_revision = env!("GENERATOR_REVISION").to_owned();
        let generator_settings = String::from(
            "stm_module! AOT; verified forward TIR; inline helpers; unrolled loops; static and metered budgets; checked u32 arithmetic; linear logs; no external backoff",
        );
        let generator_id = hash(&(&generator_revision, &generator_settings))?;
        #[cfg(target_os = "linux")]
        let binary_sha256 = digest(fs::read("/proc/self/exe")?);
        #[cfg(not(target_os = "linux"))]
        let binary_sha256 = digest(fs::read(std::env::current_exe()?)?);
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
        "../stm-ir/src/hash.rs",
        "../stm-ir/src/lib.rs",
        "../stm-ir/src/pool.rs",
        "../stm-ir/src/values.rs",
        "../stm-compiler/src/enums.rs",
        "../stm-compiler/src/generate/pool.rs",
        "../stm-compiler/src/generate.rs",
        "../stm-compiler/src/lib.rs",
        "../stm-macros/src/lib.rs",
    ] {
        sources.extend_from_slice(path.as_bytes());
        sources.extend(fs::read(base.join(path)).unwrap());
    }
    assert_eq!(env!("GENERATOR_REVISION"), digest(sources));
}

const SCHEMA_VERSION: u32 = 5;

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
            let backend = lookup(id)?;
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
    pub config: Config,
    source_sha256: String,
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

    pub fn read(path: &std::path::Path) -> Result<(Self, Vec<u8>)> {
        use std::io::Read;
        let file = fs::File::open(path)?;
        ensure!(
            file.metadata()?.len() <= Self::MAX_BYTES,
            "manifest too large"
        );
        let mut bytes = Vec::new();
        file.take(Self::MAX_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= Self::MAX_BYTES, "manifest too large");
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
        mode.check_build()?;
        let source_sha256 = digest(source);
        let source: Config = toml::from_str(source)?;
        ensure!(
            !source.full || placement.is_some(),
            "full suite requires explicit control and worker CPUs"
        );
        let count = source.workers.iter().copied().max().unwrap_or_default();
        let environment = Environment::inspect(placement, count)?;
        let config = source.resolve(mode, environment.cpus.len())?;
        let build = Build::inspect()?;
        let g05 = Audit::current(&build.binary_sha256)?;
        let environment_id = hash(&environment)?;
        let build_id = hash(&(&build, &g05))?;
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            budget: None,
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

    pub fn refresh_for_run(&mut self) -> Result<()> {
        self.check_schedule(Schedule::generate(&self.config)?)?;
        let current = Audit::current(&self.build.binary_sha256)
            .context("invalid G05 receipt, check approval and generate a new plan")?;
        ensure!(
            current == self.g05,
            "G05 receipt changed, generate a new plan"
        );
        self.environment.refresh()?;
        self.environment_id = hash(&self.environment)?;
        Ok(())
    }

    pub fn verify_metadata(&self, source: &str) -> Result<()> {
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
        ensure!(
            self.schema_version == SCHEMA_VERSION
                && self.build == Build::inspect()?
                && self.build_id == hash(&(&self.build, &self.g05))?,
            "inconsistent build, generator or audit"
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
